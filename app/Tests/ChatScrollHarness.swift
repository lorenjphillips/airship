import SwiftUI

enum ChatScrollHarness {
    static func sample(_ y: CGFloat, height: CGFloat = 10000, viewport: CGFloat = 600) -> ChatScrollRegion {
        ChatScrollRegion(ScrollGeometry(contentOffset: CGPoint(x: 0, y: y),
                                        contentSize: CGSize(width: 720, height: height),
                                        contentInsets: EdgeInsets(),
                                        containerSize: CGSize(width: 720, height: viewport)))
    }

    static func layout(_ history: ChatHistory, _ offset: CGFloat, _ height: CGFloat = 46, width: CGFloat = 720) -> ChatExtent {
        let viewport = CGRect(x: 0, y: offset, width: width, height: 600)
        let rows = [("reader", CGRect(x: 0, y: 954 + height, width: width, height: 97)),
                    ("above", CGRect(x: 0, y: 954, width: width, height: height))]
        return ChatExtent(region: .middle, height: 10000, short: true, visibleRows: ["above", "reader"], first: "above",
                          place: ChatPlace(rows, viewport: viewport, history: history))
    }

    @MainActor static func readingPosition() {
        let history = ChatHistory(), scroll = ChatScroll()
        let call = TranscriptEvent(id: "above", kind: "tool", tool: TranscriptTool(category: "task", title: "Synthetic task", status: "ok"))
        func reply(_ n: Int) -> TranscriptEvent { TranscriptEvent(id: "reader", kind: "assistant", text: "Reply \(n)") }
        history.replace(TranscriptPage(session_id: "first", events: [call, reply(0)]))
        history.browse()
        func layout(_ offset: CGFloat, _ height: CGFloat = 46, width: CGFloat = 720) -> ChatExtent {
            ChatScrollHarness.layout(history, offset, height, width: width)
        }
        let start = layout(990), tall = layout(1012, 68), readable = layout(960), fractional = layout(998.5)
        scroll.extent = start
        precondition(scroll.correction(to: layout(990, 68), scale: 2) == nil, "Opening a row without a new revision moved the reader")
        history.apply([reply(1)])
        precondition(scroll.correction(to: layout(990, 68), scale: 2) == 22, "A row that grew above the reader was not held")
        precondition(scroll.correction(to: layout(989.5, 68), scale: 2) == 22.5, "Pixel rounding moved the reader")
        precondition(scroll.correction(to: layout(970), scale: 2) == nil, "A scroll without a height change was undone")
        precondition(scroll.correction(to: layout(990, 68, width: 520), scale: 2) == nil, "Reflow during an update moved the reader")
        scroll.extent = fractional
        precondition(scroll.correction(to: layout(998.5, 68), scale: 1) == 22.5, "The corrected clip was left between pixels")
        scroll.extent = tall
        precondition(scroll.correction(to: layout(990), scale: 2) == nil, "A shrink the stack already corrected was corrected again")
        scroll.extent = readable
        precondition(scroll.correction(to: layout(960, 68), scale: 2) == nil, "A row the reader can see was pushed out of view")

        func phase(_ phase: ScrollPhase, _ offset: CGFloat) {
            scroll.phase(phase, at: .middle, offset: offset, history: history, context: false) {}
        }
        for growth: CGFloat in [22, -22] {
            let (height, offset): (CGFloat, CGFloat) = growth > 0 ? (46, 990) : (68, 1012)
            for delta: CGFloat in [0, 0.5, -0.5] {
                let final = offset + delta
                for adjustment in [0, growth] {
                    scroll.extent = layout(offset, height)
                    phase(.interacting, offset)
                    if delta != 0 {
                        let moved = layout(final, height)
                        precondition(scroll.correction(to: moved, scale: 2) == nil)
                        scroll.extent = moved
                    }
                    phase(.idle, final)
                    history.apply([reply(history.revision)])
                    let next = layout(final + adjustment, height + growth)
                    let expected = adjustment == 0 ? growth : nil
                    precondition(scroll.correction(to: next, scale: 2) == expected, "A finished gesture affected a later height change")
                    scroll.extent = next
                    precondition(scroll.correction(to: layout(final + growth, height + growth), scale: 2) == nil, "Corrected a revision twice")
                }
            }

            let prior = layout(offset, height)
            scroll.extent = prior
            phase(.interacting, offset)
            phase(.decelerating, offset)
            precondition(scroll.correction(to: prior, scale: 2) == nil)
            let final = offset + 0.5
            phase(.idle, final)
            history.apply([reply(history.revision)])
            let last = layout(final, height + growth)
            precondition(scroll.correction(to: last, scale: 2) == nil, "Corrected the last movement before layout")
            scroll.extent = last
            history.apply([reply(history.revision)])
            precondition(scroll.correction(to: layout(final, height), scale: 2) == -growth, "Skipped the next stationary revision")
        }

        phase(.interacting, 990)
        phase(.idle, 991)
        scroll.reset()
        var offset: CGFloat = 990
        scroll.extent = layout(offset)
        for step in 1...4 {
            let height = 46 + CGFloat(step) / 2
            history.apply([reply(step + 1)])
            offset += scroll.correction(to: layout(offset, height), scale: 2) ?? 0
            precondition(954 + height - offset == 10, "One-pixel revisions accumulated drift")
            scroll.extent = layout(offset, height)
        }

        scroll.extent = layout(980)
        history.toggle(call.id)
        history.apply([reply(6)])
        precondition(scroll.correction(to: layout(980, 126), scale: 2) == nil, "A concurrent revision scrolled an opened call away")
        history.toggle(call.id)
        scroll.extent = layout(990)
        history.scrollAnchor = "reader"
        var agent = call
        agent.tool?.progress = TranscriptProgress(steps: 1, latest: "Synthetic step", status: "running")
        history.reconcile(TranscriptPage(session_id: "second", events: [agent, reply(6)]))
        precondition(history.browsing && scroll.correction(to: layout(990, 68), scale: 2) == nil, "Retained IDs carried a scroll into another session")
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

        readingPosition()

        let history = ChatHistory()
        let scroll = ChatScroll()
        let rows = (0..<400).map { TranscriptEvent(id: "row-\($0)", kind: "assistant", text: "Message \($0)") }
        history.replace(TranscriptPage(events: rows, before: "older"))
        let revision = history.revision
        var pages = 0
        let middle = ChatExtent(region: .middle, height: 10000, short: true, visibleRows: ["row-120", "row-121"], first: "row-120")
        let top = ChatExtent(region: .top, height: 10000, short: true, visibleRows: ["row-0", "row-1"], first: "row-0")
        func move(_ region: ChatScrollRegion) {
            if region == .middle { scroll.extent = middle }
            if region == .top { scroll.extent = top }
            scroll.moved(to: region, history: history) {
                precondition(history.scrollAnchor == "row-0")
                pages += 1
            }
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
        precondition(history.browsing && history.scrollAnchor == "row-120")
        history.apply([TranscriptEvent(id: "new", kind: "assistant", text: "New message")])
        precondition(history.pending == 1)
        phase(.decelerating, .middle)
        for index in 0..<100000 { move(unstable[index % unstable.count]) }
        phase(.idle, .bottom)
        precondition(pages == 1 && history.browsing && history.pending == 1)
        phase(.interacting, .middle)
        move(.middle)
        phase(.idle, .top)
        precondition(pages == 1, "Paged from the middle before the top measurement arrived")
        move(.top)
        precondition(pages == 2 && history.scrollAnchor == "row-0")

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
            history.resume()
            history.scrollAnchor = nil
            phase(.tracking, .middle)
            move(.middle)
            let before = pages
            scroll.extent = top
            if geometryFirst { move(.top) }
            move(.unavailable)
            precondition(pages == before)
            scroll.phase(.interacting, at: .top, history: history, context: false) {
                precondition(history.browsing && history.scrollAnchor == "row-0")
                pages += 1
            }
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

final class SuspendedTranscript: CLIRunner {
    let path: String? = nil
    let reads = AsyncStream<CheckedContinuation<Envelope, Never>>.makeStream()

    func run(_ args: [String], host: String?, timeout: TimeInterval?) async -> Envelope {
        guard args.first == "transcript" else { return .success() }
        return await withCheckedContinuation { reads.continuation.yield($0) }
    }

    func spawnDetached(_ args: [String], host: String?, log: String) -> Envelope {
        preconditionFailure("Transcript reads must stay attached")
    }
}

extension ChatScrollHarness {
    @MainActor static func historyReads() async {
        let runner = SuspendedTranscript()
        var reads = runner.reads.stream.makeAsyncIterator()
        let store = AirshipStore(env: ["AIRSHIP_MOCK": "1"], runner: runner)
        defer { store.shutdown() }
        store.openTerminal("studio", "first")
        let chat = store.chat, target = store.terminal!, history = chat.history
        let rows = (0..<400).map { TranscriptEvent(id: "row-\($0)", text: "Preview", truncated: true) }
        let tail = TranscriptPage(session_id: "session", events: rows, before: "cursor")
        let older = Envelope.success(.object(["session_id": .string("session"), "events": .array(
            (0..<101).map { .object(["id": .string("old-\($0)")]) }
        )]))
        let failure = Envelope.local("offline", "Read failed")
        for result in [older, failure] {
            history.replace(tail)
            let page = Task { await chat.earlier(target, store: store) }
            let reply = await reads.next()!
            history.apply([TranscriptEvent(id: "live")])
            await chat.latest(target, store: store)
            precondition(!chat.paging && !history.browsing && history.pending == 0)
            reply.resume(returning: result)
            let restored = await page.value
            precondition(!restored && chat.failure == nil && !history.needsLatest)
            precondition(history.items.count == 400 && history.items.last?.id == "live")
        }

        history.replace(tail)
        let stale = Task { await chat.earlier(target, store: store) }
        let staleReply = await reads.next()!
        history.follow()
        let current = Task { await chat.earlier(target, store: store) }
        let currentReply = await reads.next()!
        staleReply.resume(returning: older)
        let moved = await stale.value
        precondition(!moved && chat.paging && history.items.first?.id == "row-0")
        currentReply.resume(returning: failure)
        let failed = await current.value
        precondition(!failed && !chat.paging && chat.failure == failure && history.canPage)
        let retry = Task { await chat.earlier(target, store: store) }
        await reads.next()!.resume(returning: older)
        let restored = await retry.value
        precondition(restored && chat.failure == nil && history.items.first?.id == "old-0" && history.needsLatest)

        history.replace(tail)
        let overlap = Task { await chat.earlier(target, store: store) }
        let same = JSONValue.object(["id": .string("row-0"), "text": .string("Preview"), "truncated": .bool(true)])
        await reads.next()!.resume(returning: .success(.object(["session_id": .string("session"), "events": .array([same])])))
        let reposition = await overlap.value
        precondition(!reposition && !history.canPage && !chat.paging)

        let full = JSONValue.object(["id": .string("row-0"), "text": .string("Complete")])
        let page = JSONValue.object(["session_id": .string("session"), "events": .array([
            .object(["id": .string("unrelated")]), full
        ])])
        for response in [full, page] {
            history.replace(tail)
            let original = history.items[0]
            let evicted = Task { await chat.full(original, target: target, store: store) }
            let reply = await reads.next()!
            history.apply((0...100).map { TranscriptEvent(id: "live-\($0)") })
            precondition(history.items.first?.id == "row-101")
            reply.resume(returning: .success(response))
            await evicted.value
            precondition(history.items.count == 400 && history.items.last?.id == "live-100" && history.pending == 0)

            history.replace(tail)
            let removed = history.items[0]
            let reused = Task { await chat.full(removed, target: target, store: store) }
            let old = await reads.next()!
            history.apply((0...100).map { TranscriptEvent(id: "live-\($0)") })
            history.browse()
            history.prepend(TranscriptPage(events: [rows[0]]))
            old.resume(returning: .success(response))
            await reused.value
            precondition(history.items[0] !== removed && history.items[0].event == rows[0] && history.pending == 0)

            history.replace(tail)
            let retained = history.items[0]
            let superseded = Task { await chat.full(retained, target: target, store: store) }
            let late = await reads.next()!
            history.apply([TranscriptEvent(id: "row-0", text: "Streamed")])
            late.resume(returning: .success(response))
            await superseded.value
            precondition(retained.event.text == "Streamed")

            history.browse()
            let valid = Task { await chat.full(retained, target: target, store: store) }
            let ready = await reads.next()!
            history.apply([TranscriptEvent(id: "pending")])
            ready.resume(returning: .success(response))
            await valid.value
            precondition(history.items[0] === retained && retained.event.text == "Complete")
            precondition(history.items.last?.id == "row-399" && history.pending == 1)
        }
        history.replace(tail)
        let disclosure = ChatDisclosure(), scroll = ChatScroll()
        scroll.moved(to: .middle, history: history) { preconditionFailure() }
        let switched = disclosure.toggle("row-0", chat: chat, scroll: scroll, delay: .zero)
        precondition(!disclosure.follows(history))
        store.openTerminal("studio", "second")
        let next = chat.history
        precondition(next !== history && disclosure.follows(next))
        await switched.value
        precondition(disclosure.follows(next) && !history.browsing)
        next.apply([TranscriptEvent(id: "tool", kind: "tool")])
        let first = disclosure.toggle("tool", chat: chat, scroll: scroll, delay: .zero)
        let second = disclosure.toggle("tool", chat: chat, scroll: scroll)
        await first.value
        precondition(!disclosure.follows(next) && !next.browsing)
        disclosure.cancel()
        await second.value
        precondition(disclosure.follows(next))
        await disclosure.toggle("tool", chat: chat, scroll: scroll, delay: .zero).value
        precondition(next.browsing)
        print("Chat history passed late pages, overlapping reads, full messages across trim and disclosure switches")
    }
}
