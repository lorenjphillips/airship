import AppKit
import OSLog
import SwiftUI
import Synchronization

private struct LayoutLog {
    var stages = [(Date(), "mount")]

    mutating func start(_ stage: String) {
        if stages.last?.1 != stage { stages.append((Date(), stage)) }
    }

    func failures() throws -> [String] {
        let subsystem = "party.airship.layout"
        Logger(subsystem: subsystem, category: "check").notice("Layout check finished")
        let store = try OSLogStore(scope: .currentProcessIdentifier)
        let entries = try store.getEntries(at: store.position(date: stages[0].0))
        var complete = false, counts: [String: Int] = [:]
        for case let entry as OSLogEntryLog in entries {
            if entry.subsystem == subsystem && entry.composedMessage == "Layout check finished" { complete = true }
            guard entry.composedMessage.contains("tried to update multiple times per frame") else { continue }
            let stage = stages.last { $0.0 <= entry.date }?.1 ?? "mount"
            let kind = entry.composedMessage.components(separatedBy: " tried to update").first ?? "SwiftUI"
            counts["\(stage) \(kind)", default: 0] += 1
        }
        var failures = counts.sorted(by: { $0.key < $1.key }).map { "\($0.key) tried to update multiple times per frame (\($0.value))" }
        if !complete { failures.append("Could not verify the layout process log") }
        return failures
    }
}

@Observable private final class Sidebar {
    var shown = false
}

private struct LayoutHost: View {
    let sidebar: Sidebar
    let store: AirshipStore
    var body: some View {
        Group {
            if let term = store.terminal, !store.showsTerminal(term) { ChatPane(term: term, chat: store.chat) }
            else { Color.clear }
        }.padding(.leading, sidebar.shown ? 320 : 0).environment(store)
    }
}

private struct SplitMix: RandomNumberGenerator {
    var state: UInt64
    mutating func next() -> UInt64 {
        state &+= 0x9E3779B97F4A7C15
        var value = state
        value = (value ^ (value >> 30)) &* 0xBF58476D1CE4E5B9
        value = (value ^ (value >> 27)) &* 0x94D049BB133111EB
        return value ^ (value >> 31)
    }
}

@main struct ChatLayoutHarness {
    static let focusTool = Notification.Name("focusTool")

    struct Work: Equatable, CustomStringConvertible {
        var follows = 0, scrolls = 0, geometry = 0, sizes = 0, heights = 0, placements = 0
        var description: String { "follow \(follows), scroll \(scrolls), geometry \(geometry), size \(sizes), viewport writes \(heights), placements \(placements)" }
    }

    struct JumpStats: CustomStringConvertible {
        var jumps = 0, mostBlank = 0, lastBlankTurn = 0
        mutating func record(blanks: Int, last: Int) {
            jumps += 1
            mostBlank = max(mostBlank, blanks)
            lastBlankTurn = max(lastBlankTurn, last)
        }
        var description: String { "\(jumps) jumps, at most \(mostBlank) blank turns, last by turn \(lastBlankTurn)" }
    }

    struct Trace {
        var active = false
        var current = Work(), total = Work()
        var turns = 0, busy = 0
        mutating func advance() {
            turns += 1
            if current != Work() { busy += 1 }
            current = Work()
        }
    }

    static let trace = Mutex(Trace())
    @MainActor static var measuringPlacements = false
    struct MeasureRow: ViewModifier {
        func body(content: Content) -> some View {
            if !measuringPlacements { content }
            else { Placement { content } }
        }
    }

    struct Placement: Layout {
        func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
            subviews[0].sizeThatFits(proposal)
        }
        func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
            record(\.placements)
            subviews[0].place(at: bounds.origin, anchor: .topLeading, proposal: proposal)
        }
    }

    @MainActor static var aims = 0
    @MainActor static var waiters: [CheckedContinuation<Void, Never>]?
    @MainActor static func correctionTick() async throws {
        guard waiters != nil else { return try await Task.sleep(for: .milliseconds(16)) }
        await withCheckedContinuation { waiters?.append($0) }
        try Task.checkCancellation()
    }

    @MainActor static func finishFrames() {
        let remaining = waiters ?? []
        waiters = nil
        measuringPlacements = false
        for waiter in remaining { waiter.resume() }
    }

    @MainActor static func frame(_ host: NSView) async {
        let ready = waiters ?? []
        waiters = []
        for waiter in ready { waiter.resume() }
        let advanced = await withCheckedContinuation { continuation in
            let timer = DispatchSource.makeTimerSource(queue: .main)
            let finish: (Bool) -> Void = { observed in
                guard !timer.isCancelled else { return }
                timer.cancel()
                continuation.resume(returning: observed)
            }
            timer.schedule(deadline: .now() + 15)
            timer.setEventHandler { finish(false) }
            timer.activate()
            let observer = CFRunLoopObserverCreateWithHandler(nil, CFRunLoopActivity.beforeWaiting.rawValue, false, Int.max) { _, _ in
                DispatchQueue.main.async { finish(true) }
            }
            CFRunLoopAddObserver(CFRunLoopGetMain(), observer, .commonModes)
        }
        precondition(advanced, "Timed out waiting for beforeWaiting at \(beat.withLock { $0.stage })")
        host.layoutSubtreeIfNeeded()
    }

    @MainActor static func loadPinned(_ chat: ChatSession, _ host: NSView, gap: () -> CGFloat, blank: () -> Bool, paceCorrections: Bool = false, load: () -> Void) async -> Bool {
        let start = ContinuousClock.now
        var correcting = false, turn = 0, drain: Int?, passed = true
        var first: String?, gaps: [String] = []
        load()
        while true {
            beat.withLock { $0.used = clock() }
            await frame(host)
            turn += 1
            if waiters?.isEmpty == false { correcting = true }
            let distance = gap(), empty = blank()
            let pinned = abs(distance) <= 13 && !empty && !chat.history.browsing
            let elapsed = start.duration(to: .now)
            if correcting && pinned && first == nil { first = "turn \(turn) after \(elapsed)" }
            if !pinned { gaps.append("\(turn)=\(distance)\(empty ? " blank" : "")\(chat.history.browsing ? " browsing" : "")") }
            let drained = correcting && aims == 0
            if drained && drain == nil { drain = turn }
            if turn == 36 || turn == drain { passed = passed && pinned }
            if (drained && turn >= 36) || elapsed >= .seconds(15) {
                print("\(beat.withLock { $0.stage }) first pin \(first ?? "never"), drain turn \(drain.map(String.init) ?? "none"), \(elapsed >= .seconds(15) ? "timed out" : "checked") on turn \(turn) after \(elapsed), gaps (turn=pt) \(gaps)")
                return passed && drained && pinned && turn >= 36 && elapsed < .seconds(15)
            }
            if !correcting { try? await Task.sleep(for: .milliseconds(5)) }
            else if paceCorrections && waiters?.isEmpty == false { try? await Task.sleep(for: .milliseconds(16)) }
        }
    }

    static func record(_ key: WritableKeyPath<Work, Int>) {
        trace.withLock {
            guard $0.active else { return }
            $0.current[keyPath: key] += 1
            $0.total[keyPath: key] += 1
            if $0.current[keyPath: key] > 100 {
                print("FAIL: chat layout repeating in one turn at \(beat.withLock { $0.stage }), \($0.current)")
                fflush(stdout)
                _exit(1)
            }
        }
    }

    final class RowMarkView: NSView {
        var id = ""
        private var mounted = false
        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            guard mounted != (window != nil) else { return }
            mounted = window != nil
            mountedRows.withLock { $0 += mounted ? 1 : -1 }
        }
    }
    static let mountedRows = Mutex(0)
    static let lastGeometry = Mutex("unavailable")
    struct RowMark: NSViewRepresentable {
        let id: String
        func makeNSView(context: Context) -> RowMarkView { RowMarkView() }
        func updateNSView(_ view: RowMarkView, context: Context) { view.id = id }
    }

    static let passes = Mutex([String]())
    static let beat = Mutex((used: clock(), stage: "launch"))
    static let passLimit = 300, stallLimit = 8.0

    static func sample(_ geometry: ScrollGeometry) {
        let line = String(format: "%.0f/%.0f/%.0f", geometry.contentOffset.y, geometry.contentSize.height, geometry.containerSize.height)
        lastGeometry.withLock { $0 = line }
        passes.withLock { $0.append(line) }
    }

    static func watch() {
        Thread.detachNewThread {
            while true {
                Thread.sleep(forTimeInterval: 0.1)
                let last = beat.withLock { $0 }
                guard Double(clock() - last.used) / Double(CLOCKS_PER_SEC) > stallLimit else { continue }
                print("FAIL: main thread spent over \(stallLimit) s in one turn at \(last.stage): " + passes.withLock { $0.suffix(8).joined(separator: " ") })
                print("Last offset/content height/viewport height: \(lastGeometry.withLock { $0 }), mounted rows: \(mountedRows.withLock { $0 })")
                fflush(stdout)
                _exit(1)
            }
        }
    }

    static func tool(_ id: String) -> TranscriptEvent {
        TranscriptEvent(id: id, kind: "tool", tool: TranscriptTool(name: "shell", category: "command", title: "synthetic " + id, status: "ok"))
    }

    static func reply(_ id: String, lines: Int) -> TranscriptEvent {
        TranscriptEvent(id: id, kind: "assistant", text: "\(id): " + (0..<lines).map { "Line \($0) of synthetic text" }.joined(separator: "\n\n"))
    }

    @MainActor static func views<T: NSView>(_ type: T.Type, in root: NSView) -> [T] {
        ((root as? T).map { [$0] } ?? []) + root.subviews.flatMap { views(type, in: $0) }
    }

    @MainActor static func quietAppends(_ chat: ChatSession, host: NSView, gap: () -> CGFloat, blank: () -> Bool, fail: (String) -> Void, latest: () -> Void) async {
        var mixedRows = SplitMix(state: 99)
        var maximumGap: CGFloat = 0
        measuringPlacements = true
        waiters = []
        for round in 0..<8 {
            let count = round.isMultiple(of: 2) ? 120 : 400
            let allowRuns = round < 4
            var rows = (0..<(count - 2)).map { index -> TranscriptEvent in
                let id = "mixed-\(round)-\(index)"
                switch Int.random(in: 0..<4, using: &mixedRows) {
                case 0, 1: return allowRuns || index.isMultiple(of: 2) ? tool(id) : reply(id, lines: 1)
                case 2: return TranscriptEvent(id: id, kind: "assistant", text: String(repeating: "Synthetic words. ", count: Int.random(in: 1...200, using: &mixedRows)))
                default: return reply(id, lines: Int.random(in: 1...60, using: &mixedRows))
                }
            }
            rows += [reply("long-\(round)", lines: 90), tool("last-\(round)")]
            for length in [1, 70] {
                let stage = "quiet append \(count) round \(round) length \(length)"
                beat.withLock { $0 = (clock(), stage) }
                let pinned = await loadPinned(chat, host, gap: gap, blank: blank) {
                    chat.history.replace(TranscriptPage(session_id: "synthetic-0", events: rows, before: "earlier"))
                    latest()
                }
                guard pinned, !chat.history.browsing else {
                    fail("\(stage) failed to pin at load, gap \(gap())")
                    continue
                }
                chat.history.apply([TranscriptEvent(id: stage, kind: "assistant", text: String(repeating: "One more reply. ", count: length))])
                for _ in 0..<36 { await frame(host) }
                for _ in 0..<8 {
                    await frame(host)
                    let distance = abs(gap())
                    maximumGap = max(maximumGap, distance)
                    guard distance <= 13, !blank(), !chat.history.browsing else {
                        fail("\(stage) failed to stay pinned, gap \(distance)")
                        break
                    }
                }
            }
        }
        print("Quiet appends after corrections, maximum bottom gap \(maximumGap) pt")
        finishFrames()
    }

    @MainActor static func streams(_ chat: ChatSession, unit: Unit, host: NSView, gap: () -> CGFloat, blank: () -> Bool, fail: (String) -> Void) async {
        measuringPlacements = true
        waiters = []
        let pending = ConversationInput(text: "Review the results", command: ["send", "live"], phase: .queued)
        chat.inputs = [pending]
        let normalLimit = ChatHistory.limit
        ChatHistory.limit = 8000
        for count in [200, 2000, 8000] {
            let stage = "stream \(count)"
            beat.withLock { $0 = (clock(), stage) }
            let rows = (0..<count).map { index -> TranscriptEvent in
                let id = "history-\(index)"
                switch (count - index) % 4 {
                case 0, 2: return tool(id)
                case 3: return TranscriptEvent(id: id, kind: "assistant", text: String(repeating: "Wrapped synthetic response. ", count: 40 + index % 100))
                default: return reply(id, lines: 1)
                }
            }
            let pinned = await loadPinned(chat, host, gap: gap, blank: blank, paceCorrections: true) {
                chat.history.replace(TranscriptPage(session_id: "live-session", events: rows))
            }
            guard pinned, !chat.history.browsing else {
                fail("\(stage) failed to pin at load, gap \(gap())")
                continue
            }
            var scrolls = 0, placements = 0, peak = 0, peakPlacements = 0, stationary = 0, missed = 0, follows = 0
            var cpu: UInt64 = 0
            let lengths = [15, 30, 50, 70, 1]
            for index in 0..<200 {
                beat.withLock { $0 = (clock(), "\(stage) revision \(index)") }
                let unchanged = index % 2 == 1
                let text = String(repeating: "Streaming reply. ", count: lengths[index / 2 % lengths.count])
                let event = TranscriptEvent(id: "history-\(count - 1)", ts: Double(index), kind: "assistant", text: text)
                let prior = chat.history.revision
                trace.withLock { $0 = Trace(active: true) }
                let start = clock_gettime_nsec_np(CLOCK_THREAD_CPUTIME_ID)
                chat.history.apply([event])
                for _ in 0..<6 { await frame(host) }
                cpu += clock_gettime_nsec_np(CLOCK_THREAD_CPUTIME_ID) - start
                let work = trace.withLock { value in defer { value = Trace() }; return value.total }
                guard chat.history.items.count == count, chat.history.revision == prior + 1,
                      chat.queueProjection(unit).inputs.map(\.id) == [pending.id], !chat.history.browsing else {
                    fail("\(stage) lost history, revision, pending input or follow at \(index)")
                    break
                }
                if abs(gap()) > 13 || blank() { missed += 1 }
                follows += work.follows
                scrolls += work.scrolls
                placements += work.placements
                peak = max(peak, work.scrolls)
                peakPlacements = max(peakPlacements, work.placements)
                if unchanged { stationary += work.scrolls }
            }
            trace.withLock { $0 = Trace(active: true) }
            for _ in 0..<36 { await frame(host) }
            let idle = trace.withLock { value in defer { value = Trace() }; return value.total }
            let ms = String(format: "%.3f", Double(cpu) / 200_000_000)
            print("\(stage) 200 revisions, \(follows) follows, \(scrolls) scrolls (max \(peak), stationary \(stationary)), \(placements) placements (max \(peakPlacements)), \(ms) ms CPU/revision, missed \(missed), idle \(idle.scrolls)")
            if follows != 200 || placements == 0 || peakPlacements > 40 || missed > 0 || peak > 1 || stationary > 0 || idle.scrolls > 0 {
                fail("\(stage) exceeded pinned scrolling budget or missed updates")
            }
        }
        ChatHistory.limit = normalLimit
        chat.inputs = []
        finishFrames()
    }

    @MainActor static func scrollingAboveReader(fail: (String) -> Void) {
        let view = NSScrollView(frame: CGRect(x: 0, y: 0, width: 720, height: 600))
        view.documentView = NSView(frame: CGRect(x: 0, y: 0, width: 720, height: 10000))
        let clip = view.contentView, history = ChatHistory(), scroll = ChatScroll()
        history.replace(TranscriptPage(events: [tool("above"), reply("reader", lines: 1)]))
        history.browse()
        for growth: CGFloat in [22, -22] {
            let (height, offset): (CGFloat, CGFloat) = growth > 0 ? (46, 990) : (68, 1012)
            for delta: CGFloat in [22, -22, 20, -20, 0.5, -0.5] {
                for adjustment in [0, growth] {
                    let final = offset + delta + adjustment
                    let start = ChatScrollHarness.layout(history, offset, height)
                    scroll.extent = start
                    scroll.phase(.interacting, at: .middle, offset: offset, history: history, context: false) {}
                    if delta < 0 { scroll.phase(.decelerating, at: .middle, offset: offset, history: history, context: false) {} }
                    scroll.hold(start, in: view)
                    clip.scroll(to: CGPoint(x: 0, y: final))
                    history.apply([TranscriptEvent(id: "above", ts: Double(history.revision), kind: "tool")])
                    let next = ChatScrollHarness.layout(history, final, height + growth)
                    trace.withLock { $0 = Trace(active: true) }
                    scroll.hold(next, in: view)
                    let count = trace.withLock { value in defer { value = Trace() }; return value.total.scrolls }
                    if count != 0 || clip.bounds.minY != final {
                        fail("Scroll of \(delta) with growth \(growth) and stack adjustment \(adjustment) landed at \(clip.bounds.minY) instead of \(final) with \(count) corrections")
                    }
                    scroll.extent = next
                    scroll.phase(.idle, at: .middle, offset: final, history: history, context: false) {}
                }
            }
        }
    }

    @MainActor static func main() async throws {
        var log = LayoutLog()
        _ = NSApplication.shared
        NSApp.setActivationPolicy(.prohibited)
        let activity = ProcessInfo.processInfo.beginActivity(options: [.userInitiatedAllowingIdleSystemSleep, .latencyCritical], reason: "Chat layout check")
        defer { ProcessInfo.processInfo.endActivity(activity) }
        let store = AirshipStore(env: ["AIRSHIP_MOCK": "1", "AIRSHIP_PREVIEW": "1"], feedsEnabled: false)
        defer { store.shutdown() }
        store.inventory = [InventoryHost(id: "box-a", local: true)]
        store.frames["box-a"] = HostStatus(id: "box-a", units: (0...1).map {
            Unit(name: "thread-\($0)", runtime: "codex", activity: "working", session_id: "synthetic-\($0)", dir: NSHomeDirectory())
        })
        store.openTerminal("box-a", "thread-0")
        let chat = store.chat
        chat.close()
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 900, height: 760), styleMask: [.titled, .resizable], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        let sidebar = Sidebar()
        let host = NSHostingView(rootView: LayoutHost(sidebar: sidebar, store: store))
        window.contentView = host
        defer { window.close() }
        watch()

        var failed = false, changes = 0, busiest = 0
        func fail(_ message: String) {
            failed = true
            let scroll = scroller()
            let offset = scroll?.contentView.bounds.minY ?? .nan
            let content = scroll?.documentView?.frame.height ?? .nan
            let viewport = scroll?.contentView.bounds.height ?? .nan
            print("FAIL: \(message), offset \(offset), content height \(content), viewport height \(viewport), mounted rows \(mountedRows.withLock { $0 })")
            fflush(stdout)
        }
        func turn(_ stage: String, interval: Duration = .milliseconds(1)) async {
            log.start(stage)
            beat.withLock { $0 = (clock(), stage) }
            try? await Task.sleep(for: interval)
            host.layoutSubtreeIfNeeded()
        }
        func settle(_ seconds: Double, _ stage: String) async {
            let end = Date().addingTimeInterval(seconds)
            repeat { await turn(stage) } while Date() < end
        }
        func change(_ stage: String, drainCorrections: Bool = false, _ action: () -> Void) async {
            log.start(stage)
            passes.withLock { $0 = [] }
            beat.withLock { $0 = (clock(), stage) }
            var quiet = 0, total = 0, tail: [String] = []
            if drainCorrections { waiters = [] }
            defer { if drainCorrections { finishFrames() } }
            let deadline = ContinuousClock.now + .seconds(3)
            action()
            repeat {
                if drainCorrections {
                    beat.withLock { $0 = (clock(), stage) }
                    await frame(host)
                    if ContinuousClock.now >= deadline { fail(stage + ": corrections never settled"); return }
                } else { await turn(stage) }
                let seen = passes.withLock { values in defer { values = [] }; return values }
                quiet = seen.isEmpty && (!drainCorrections || aims == 0) ? quiet + 1 : 0
                if !seen.isEmpty { total += seen.count; tail = (tail + seen).suffix(6) }
            } while quiet < 12 && total <= passLimit
            changes += 1
            busiest = max(busiest, total)
            if total > passLimit { fail("\(stage): layout never settled, offset/content/viewport " + tail.joined(separator: " ")) }
        }
        func expect(_ stage: String, by end: ContinuousClock.Instant = .now + .seconds(3), _ condition: () -> Bool, _ detail: () -> String) async {
            var since: ContinuousClock.Instant?
            while ContinuousClock.now < end {
                await turn(stage)
                since = condition() ? since ?? .now : nil
                let now = ContinuousClock.now
                if let since, now <= end, since.duration(to: now) > .milliseconds(100) { return }
            }
            fail(stage + ": " + detail())
        }
        func loadedPage(_ stage: String, first: String) async {
            await expect(stage, by: .now + .seconds(15), { chat.history.items.first?.id == first }) { "earlier page starting with \(first) did not load" }
        }
        func resize(_ height: Int) { window.setContentSize(NSSize(width: 900, height: height)) }
        func openRuns() {
            for row in chat.history.rows() { if case .run(let run, open: false) = row.content { chat.history.toggle(run.id) } }
        }
        func act(_ id: ShortcutID) { NotificationCenter.default.post(name: .airshipChatAction, object: id) }

        await settle(0.3, "mount")
        func scroller() -> NSScrollView? { views(NSScrollView.self, in: host).max { $0.frame.width * $0.frame.height < $1.frame.width * $1.frame.height } }
        func gap() -> CGFloat { scroller().flatMap { scroll in scroll.documentView.map { $0.frame.height - scroll.contentView.bounds.maxY } } ?? .infinity }
        func places() -> [String: CGFloat] {
            guard let clip = scroller()?.contentView else { return [:] }
            return Dictionary(views(MessageTextView.self, in: host).map { text in (String(text.string.prefix { $0 != ":" }), text.convert(text.bounds, to: clip).minY - clip.bounds.minY) }, uniquingKeysWith: { first, _ in first })
        }
        func blank() -> Bool {
            guard let clip = scroller()?.contentView else { return true }
            return !views(RowMarkView.self, in: host).contains { !$0.convert($0.bounds, to: clip).intersection(clip.bounds).isEmpty }
        }
        enum Jump { case standard, latest, animated }
        var jumps = JumpStats(), latestJumps = JumpStats()
        func jump(_ stage: String, _ kind: Jump = .standard, _ action: () -> Void) async {
            log.start(stage)
            let drain = 36
            var blanks = 0, lastBlank = 0, missedBottom = false
            if kind != .animated { waiters = [] }
            defer { finishFrames() }
            action()
            for index in 1...(drain + 8) {
                if kind == .animated { await turn(stage, interval: .milliseconds(16)) }
                else {
                    beat.withLock { $0 = (clock(), stage) }
                    await frame(host)
                }
                if blank() { blanks += 1; lastBlank = index }
                if kind == .latest, index > drain {
                    let pinned = !chat.history.browsing && abs(gap()) <= 13
                    if !pinned { missedBottom = true }
                }
            }
            jumps.record(blanks: blanks, last: lastBlank)
            if kind == .latest { latestJumps.record(blanks: blanks, last: lastBlank) }
            if lastBlank > drain || missedBottom {
                fail("\(stage): \(blanks) blank turns, last on turn \(lastBlank), missed bottom \(missedBottom)")
            }
        }
        func latest(_ stage: String) async {
            await jump(stage, .latest) { act(.chatLatest) }
        }
        func pinned(_ stage: String, _ action: () -> Void = {}) async {
            let end = ContinuousClock.now + .seconds(3)
            action()
            await expect(stage, by: end, { !blank() && abs(gap()) <= 13 }) { "blank or \(gap()) points from the bottom" }
        }
        func held(_ stage: String, _ action: () -> Void) async {
            guard let mark = places().first else { fail(stage + ": no reply on screen"); return }
            let end = ContinuousClock.now + .seconds(3)
            action()
            await settle(0.15, stage)
            await expect(stage, by: end, { places()[mark.key].map { abs($0 - mark.value) <= 1.5 } ?? false }) { "\(mark.key) moved from \(mark.value) to \(places()[mark.key] ?? .nan)" }
        }

        func shown(_ stage: String, _ row: String) async {
            await expect(stage, { places()[row].map { abs($0) <= 1.5 } ?? false }) { "\(row) is at \(places()[row] ?? .nan), not the top" }
        }

        log.start("quiet appends")
        await quietAppends(chat, host: host, gap: gap, blank: blank, fail: fail) { act(.chatLatest) }

        var page = TranscriptPage(session_id: "synthetic-0", events: (0..<120).map { $0 % 3 == 1 ? tool("row-\($0)") : reply("row-\($0)", lines: 1 + $0 * 7919 % 8) })
        page.before = "earlier"
        chat.history.replace(page)
        act(.chatLatest)
        await pinned("pinned after load")
        await pinned("pinned after live events") {
            chat.history.apply([reply("row-120", lines: 3), tool("row-121"), reply("row-122", lines: 4)])
        }
        await pinned("pinned while a reply grows") { chat.history.apply([reply("row-122", lines: 12)]) }
        let agent = TranscriptEvent(id: "agent", kind: "tool", tool: TranscriptTool(category: "task", title: "synthetic agent", status: "running"))
        await pinned("pinned above an agent") { chat.history.apply([agent]) }
        let plain = scroller()?.documentView?.frame.height ?? .nan
        var busy = agent
        busy.tool?.progress = TranscriptProgress(steps: 12, latest: "synthetic step", status: "running")
        chat.history.apply([busy])
        await expect("agent progress line", { (scroller()?.documentView?.frame.height ?? .nan) > plain + 10 }) { "the row did not grow for its progress" }
        await pinned("pinned while an agent reports progress")
        for height in [460, 1040, 520, 900, 640] { await pinned("pinned at height \(height)") { resize(height) } }
        await pinned("pinned above a notice") { chat.ended = true }
        await pinned("pinned after the notice") { chat.ended = false }

        chat.find.show(chat.history.items); chat.find.query = "row-60:"; chat.find.update(chat.history.items, scroll: true)
        await shown("find", "row-60")
        chat.find.close()
        await settle(0.1, "find closes")
        await held("browsing above a notice") { chat.ended = true }
        await held("browsing after the notice") { chat.ended = false }
        await held("browsing during live events") { chat.history.apply([reply("row-123", lines: 9)]) }
        let earlier: [JSONValue] = (0..<40).map { .object(["id": .string("early-\($0)"), "kind": .string("assistant"), "text": .string(String(repeating: "words ", count: 1 + $0 * 31 % 60))]) }
        (store.cli as? MockCLI)?.useChatResponse("transcript", .success(.object(["session_id": .string("synthetic-0"), "events": .array(earlier), "before": .string("older")])))
        act(.chatEarlier)
        await loadedPage("paging", first: "early-0")
        await shown("paging keeps place", "row-60")

        let table = "| Step | Result | Notes |\n| --- | --- | --- |\n" + String(repeating: "| Check | Complete | Synthetic result with several words |\n", count: 100)
        let events = (0..<400).map { index in
            index % 20 == 17 ? TranscriptEvent(id: "table-\(index)", kind: "assistant", text: table) : tool("tool-\(index)")
        }
        await change("open session with tables", drainCorrections: true) {
            resize(520)
            store.openTerminal("box-a", "thread-1")
            chat.history.replace(TranscriptPage(session_id: "synthetic-1", events: events, before: "earlier"))
            openRuns()
        }
        await expect("latest after tables", { !blank() && abs(gap()) <= 13 }) { "blank or missed bottom by \(gap()) points" }
        guard let target = store.terminal else { preconditionFailure("No table session") }
        await change("held queue and failed transcript page", drainCorrections: true) {
            let warning = Blocked(kind: "input_held", text: "Submit or clear the text in Terminal to resume delivery.", fingerprint: "held")
            store.frames["box-a"]?.units?[1].activity = "needs_you"
            store.frames["box-a"]?.units?[1].blocked = warning
            chat.dialog = warning
            chat.observeQueue(MessageQueue(revision: 1, messages: [QueuedMessage(id: "pending", text: "Check output", status: "delivery_unknown")]), target: target)
            chat.failure = .local("page_failed", "Could not load the transcript page", hint: "Check the host connection and retry.")
        }
        await expect("transcript above both warnings", { !blank() }) { "no rows visible" }
        await change("hide chat for terminal") { store.terminalModes[target.id] = true }
        chat.observeQueue(MessageQueue(revision: 2), target: target)
        store.frames["box-a"]?.units?[1].blocked = nil
        store.frames["box-a"]?.units?[1].activity = "working"
        await jump("reopen chat after reconciliation") { store.terminalModes[target.id] = false }
        await change("switch away from tables") { store.openTerminal("box-a", "thread-0") }
        await shown("restored after session switch", "row-60")
        let original = store.cli, suspended = SuspendedTranscript()
        store.cli = suspended
        var reads = suspended.reads.stream.makeAsyncIterator()
        act(.chatEarlier)
        let pageReply = await reads.next()!
        chat.find.show(chat.history.items); chat.find.query = "row-30:"; chat.find.update(chat.history.items, scroll: true)
        await shown("find while paging", "row-30")
        chat.find.close()
        await settle(0.1, "close find while paging")
        trace.withLock { $0 = Trace(active: true) }
        let older = JSONValue.object(["id": .string("older"), "kind": .string("assistant"), "text": .string("Older message")])
        pageReply.resume(returning: .success(.object(["session_id": .string("synthetic-0"), "events": .array([older])])))
        await loadedPage("late page", first: "older")
        let late = trace.withLock { value in defer { value = Trace() }; return value.total }
        if late.scrolls != 0 { fail("late page scrolled after Find moved the reader to row-30") }
        store.cli = original
        await latest("jump to latest")

        let observer = CFRunLoopObserverCreateWithHandler(nil, CFRunLoopActivity.beforeSources.rawValue, true, 0) { _, _ in
            trace.withLock { $0.advance() }
        }
        CFRunLoopAddObserver(CFRunLoopGetMain(), observer, .commonModes)
        let unit = Unit(name: "live", runtime: "codex", activity: "working", session_id: "live-session", unit_id: "live-unit", conversation_revision: 1)
        store.inventory.append(InventoryHost(id: "box-b", local: false))
        store.frames["box-b"] = HostStatus(id: "box-b", units: [unit])
        store.openTerminal("box-b", "live")
        guard let live = store.terminal, let cli = store.cli as? MockCLI else { preconditionFailure("No live fixture") }
        cli.useChatResponse("transcript", .success(.object(["session_id": .string("live-session"), "events": .array([])])))
        await chat.open(live, store: store)
        let mixed = (0..<400).map { index in
            index.isMultiple(of: 3) ? reply("mixed-\(index)", lines: index.isMultiple(of: 33) ? 80 : 1 + index % 9) : tool("mixed-\(index)")
        }
        chat.history.replace(TranscriptPage(session_id: "live-session", events: mixed))
        await pinned("live tail")
        var revision = 0
        func deliverPair(_ name: String, browsing: Bool, animated: Bool = false) async {
            log.start(name)
            let reader = places()["mixed-150"]
            let texts = ["\(name) A", "\(name) B"]
            var liveWork = Work()
            func step(_ stage: String) async {
                await turn(name + " " + stage, interval: .milliseconds(16))
                if blank() { fail("\(name) \(stage) left the transcript blank") }
                if browsing, reader == nil || abs((places()["mixed-150"] ?? .infinity) - (reader ?? 0)) > 1.5 {
                    fail("\(name) \(stage) moved the reader")
                }
            }
            trace.withLock { $0 = Trace(active: true) }
            for (index, text) in texts.enumerated() {
                let id = "message-\(text)", event = "event-\(text)"
                let send = "send \(index + 1)"
                cli.useChatResponse("send", .success(.object(["result": .string("queued"), "message_id": .string(id)])))
                chat.draft = text
                chat.send(live, store: store)
                for _ in 0..<20 where chat.sending { await turn(text) }
                var message = QueuedMessage(id: id, text: text, status: "delivering", session_id: unit.session_id, conversation_revision: 1)
                revision += 1
                chat.observeQueue(MessageQueue(revision: revision, messages: [message]), target: live)
                let streaming = "stream-\(text)"
                let additions = [tool("tool-\(text)"), reply(streaming, lines: 2)]
                if animated && index == 0 {
                    await jump(name + " sidebar and trim", .animated) {
                        withAnimation(Motion.panel) {
                            sidebar.shown = true
                            chat.history.apply(additions)
                        }
                    }
                    await pinned(name + " after trim")
                } else { chat.history.apply(additions) }
                await step(send + " pending")
                guard chat.queueProjection(unit).inputs.contains(where: { $0.messageID == id }) else {
                    fail("missing pending input \(text)")
                    return
                }
                chat.history.apply([reply(streaming, lines: 11)])
                await step(send + " working")
                func confirm() {
                    message.status = "delivered"
                    message.native_event_id = event
                    revision += 1
                    chat.observeQueue(MessageQueue(revision: revision, messages: [message]), target: live)
                }
                func publish() {
                    chat.history.apply([TranscriptEvent(id: event, kind: "user", text: text)])
                    chat.observeInputs(target: live)
                }
                let queueFirst = (index == 0) != browsing
                if queueFirst { confirm() } else { publish() }
                await step(send + " first signal")
                if index == 1 {
                    liveWork = trace.withLock { value in defer { value = Trace(active: true) }; return value.total }
                    print("\(name) live \(liveWork)")
                }
                if animated && index == 0 {
                    await jump(name + " delivery", .animated) {
                        withAnimation(Motion.panel) { sidebar.shown = false; publish() }
                    }
                    await pinned(name + " after sidebar")
                } else if queueFirst { publish() } else { confirm() }
                if index == 0 { await step(send + " confirmed") }
            }
            for _ in 0..<32 { await step("drain") }
            let drained = trace.withLock { $0.total }
            for _ in 0..<8 { await step("idle") }
            let sample = trace.withLock { value in defer { value = Trace() }; return value }
            print("\(name) after final delivery \(sample.total), \(sample.busy) busy turns of \(sample.turns)")
            if sample.busy > 8 || sample.total != drained || sample.turns == 0 {
                fail("\(name) did not settle after delivery, \(sample.total)")
            }
            if browsing {
                if !chat.history.browsing || liveWork.scrolls + sample.total.scrolls != 0 { fail("\(name) scrolled while reading earlier messages") }
                await latest(name + " return to latest")
            } else if liveWork.follows == 0 || liveWork.scrolls == 0 || liveWork.geometry == 0 {
                fail("\(name) did not exercise live scrolling")
            }
            await pinned(name + " delivered")
            if views(MessageTextView.self, in: host).count(where: { $0.string == texts.last && !$0.visibleRect.isEmpty }) != 1 {
                fail("\(name) expected one visible copy of the last input")
            }
            for text in texts {
                if chat.history.items.count(where: { $0.kind == "user" && $0.event.text == text }) != 1 ||
                    chat.queueProjection(unit).inputs.contains(where: { $0.text == text }) {
                    fail("\(text) missing or duplicated after delivery")
                }
            }
        }
        await deliverPair("following", browsing: false)
        chat.find.show(chat.history.items); chat.find.query = "mixed-150:"; chat.find.update(chat.history.items, scroll: true)
        await shown("read during delivery", "mixed-150")
        chat.find.close()
        await settle(0.1, "close live find")
        await deliverPair("browsing", browsing: true)
        log.start("fill window")
        let extra = (0..<ChatHistory.slack).map { tool("extra-\($0)") }
        let rows = extra + mixed
        chat.history.replace(TranscriptPage(session_id: "live-session", events: Array(rows.prefix(ChatHistory.limit))))
        chat.history.apply(Array(rows.dropFirst(ChatHistory.limit)))
        await pinned("full window")
        if chat.history.items.count != ChatHistory.limit + ChatHistory.slack { fail("window did not fill") }
        await deliverPair("trimming", browsing: false, animated: true)
        if chat.history.items.contains(where: { $0.id == extra.first?.id }) {
            fail("delivery did not trim the full history")
        }
        log.start("streams")
        await streams(chat, unit: unit, host: host, gap: gap, blank: blank, fail: fail)
        CFRunLoopRemoveObserver(CFRunLoopGetMain(), observer, .commonModes)
        store.openTerminal("box-a", "thread-0")

        var random = SplitMix(state: 15)
        for shape in 1...20 {
            let rows = Int.random(in: 25...160, using: &random), period = Int.random(in: 6...60, using: &random)
            let lines = Int.random(in: 40...130, using: &random), after = Int.random(in: 0...5, using: &random)
            let words = Int.random(in: 0..<4, using: &random)
            let events = (0..<rows).map { index in
                let id = "row-\(shape)-\(index)"
                if (rows - 1 - index - after) % period == 0 { return reply(id, lines: lines) }
                return words > 0 && index * 7919 % 5 < words ? TranscriptEvent(id: id, kind: "assistant", text: String(repeating: "Synthetic words. ", count: 1 + index * 104729 % 60)) : tool(id)
            }
            let name = "shape \(shape)"
            resize(Int.random(in: 500...1100, using: &random))
            chat.history.replace(TranscriptPage(session_id: "synthetic-0", events: events))
            if shape % 2 == 0 { openRuns() }
            for _ in 0..<Int.random(in: 1...16, using: &random) { await turn(name + " load") }
            act(.chatLatest)
            for _ in 0..<Int.random(in: 1...16, using: &random) { await turn(name + " latest") }
            await change(name + " browse") { chat.history.browse() }
            for _ in 0..<2 {
                let height = Int.random(in: 380...1200, using: &random)
                await change(name + " resize to \(height)") { resize(height) }
            }
            await change(name + " notice") { chat.ended = true }
            await change(name + " follow") { chat.history.follow() }
            await change(name + " event") { chat.history.apply([reply("live-\(shape)", lines: 6), tool("live-tool-\(shape)")]) }
            await change(name + " queue") { chat.inputs = (0..<3).map { ConversationInput(text: "Queued \($0)", command: ["send", "thread-0"], phase: .queued) } }
            await change(name + " quiet dock") { chat.inputs = []; chat.ended = false }
        }

        chat.find.show(chat.history.items)
        for shape in 1...14 {
            let rows = Int.random(in: 40...380, using: &random), period = Int.random(in: 6...60, using: &random)
            let lines = Int.random(in: 40...130, using: &random), words = Int.random(in: 0..<4, using: &random)
            let name = "jump shape \(shape)"
            resize(Int.random(in: 500...1100, using: &random))
            var page = TranscriptPage(session_id: "synthetic-0", events: (0..<rows).map { index in
                let id = "jump-\(shape)-\(index)"
                if index % period == 0 { return reply(id, lines: lines) }
                return index * 7919 % 5 < words ? TranscriptEvent(id: id, kind: "assistant", text: id + ": " + String(repeating: "Synthetic words. ", count: 1 + index * 104729 % 60)) : tool(id)
            })
            page.before = "earlier"
            await jump(name + " load") { chat.history.replace(page); if shape % 2 == 0 { openRuns() } }
            let target = Int.random(in: 0..<rows, using: &random) / period * period
            await jump(name + " find \(target)") { chat.find.query = "jump-\(shape)-\(target):"; chat.find.update(chat.history.items, scroll: true) }
            let earlier: [JSONValue] = (0..<40).map { .object(["id": .string("early-\(shape)-\($0)"), "kind": .string("assistant"), "text": .string(String(repeating: "words ", count: 1 + $0 * 31 % 60))]) }
            (store.cli as? MockCLI)?.useChatResponse("transcript", .success(.object(["session_id": .string("synthetic-0"), "events": .array(earlier)])))
            await jump(name + " earlier") { act(.chatEarlier) }
            if chat.history.items.first?.id != "early-\(shape)-0" || !chat.history.browsing {
                fail(name + " did not load the earlier page before Jump to Latest")
            }
            await latest(name + " latest")
            await jump(name + " resize") { resize(Int.random(in: 380...1200, using: &random)) }
            await jump(name + " event") { chat.history.apply([reply("jump-live-\(shape)", lines: 40)]) }
        }
        func selectedLine(_ stage: String, prefix: String, ordinal: Int = 0) async {
            let query = chat.find.query
            var detail = ""
            await expect(stage, {
                var active = 0, visible = false
                for text in views(MessageTextView.self, in: host) {
                    guard let layout = text.layoutManager, let container = text.textContainer else { continue }
                    for (index, hit) in FindText.ranges(text.string, query).enumerated() {
                        let mark = layout.temporaryAttribute(.underlineStyle, atCharacterIndex: hit.location, effectiveRange: nil)
                        guard mark as? Int == NSUnderlineStyle.double.rawValue else { continue }
                        active += 1
                        guard text.string.hasPrefix(prefix), index == ordinal else { continue }
                        let glyphs = layout.glyphRange(forCharacterRange: hit, actualCharacterRange: nil)
                        let rect = layout.boundingRect(forGlyphRange: glyphs, in: container).offsetBy(dx: text.textContainerOrigin.x, dy: text.textContainerOrigin.y)
                        let viewport = text.visibleRect
                        visible = rect.height > 0 && rect.minY >= viewport.minY - 1 && rect.maxY <= viewport.maxY + 1
                        detail = "glyphs \(rect.minY)...\(rect.maxY), visible \(viewport.minY)...\(viewport.maxY)"
                    }
                }
                if active != 1 { detail = "\(active) active marks" }
                return active == 1 && visible
            }) { "expected hit \(ordinal) in \(prefix), \(detail)" }
        }
        let tall = "tall-reply"
        var longReply = reply(tall, lines: 4000)
        longReply.text = longReply.text?.replacingOccurrences(of: "Line 2 of", with: "Needle 2 of")
            .replacingOccurrences(of: "Line 3998 of", with: "Needle 3998 of")
        let tallPage = TranscriptPage(session_id: "synthetic-0", events: [reply("above", lines: 3), longReply, reply("below", lines: 3)])
        func findTallReply(_ stage: String, replace: () -> Void) async {
            log.start(stage)
            waiters = []
            defer { finishFrames() }
            replace()
            chat.find.query = tall + ":"; chat.find.update(chat.history.items, scroll: true)
            let drain = 36
            var positions: [CGFloat] = []
            for index in 1...(drain + 8) {
                beat.withLock { $0 = (clock(), stage) }
                await frame(host)
                if index > drain { positions.append(places()[tall] ?? .nan) }
            }
            let scroll = scroller()
            print("\(stage): \(tall) at \(positions), offset \(scroll?.contentView.bounds.minY ?? .nan), content height \(scroll?.documentView?.frame.height ?? .nan)")
            if chat.find.current?.event != tall || !positions.allSatisfy({ abs($0) <= 1.5 }) {
                fail("\(stage): expected Find at the top of \(tall), positions \(positions)")
            }
        }
        await findTallReply("find after in-place replacement") { chat.history.replace(tallPage) }
        await shown("tall reply", tall)
        chat.history.scrollAnchor = tall
        chat.find.update(chat.history.items, scroll: true)
        for _ in 0..<60 where !failed {
            await turn("tall reply")
            if !(places()[tall].map { abs($0) <= 1.5 } ?? false) { fail("tall reply: a reply that fills the screen was treated as blank") }
        }
        await jump("find first line") { chat.find.query = "needle"; chat.find.update(chat.history.items, scroll: true) }
        await selectedLine("near start", prefix: tall)
        await jump("next in tall reply") { chat.find.step(1) }
        await selectedLine("near end", prefix: tall, ordinal: 1)
        await jump("previous in tall reply") { chat.find.step(-1) }
        await selectedLine("back near start", prefix: tall)

        let input = try JSONDecoder().decode(TranscriptTool.Input.self, from: Data(#"{"preview":"argument-only needle needle"}"#.utf8))
        let diff = "+change\n" + String(repeating: "+line\n", count: 120) + "+needle"
        let output = "result\n" + String(repeating: "line\n", count: 120) + "needle"
        let call = TranscriptTool(title: "Run", input: input, result: .init(text: output, diff: diff))
        resize(600)
        chat.history.replace(TranscriptPage(session_id: "synthetic-0", events: [
            reply("before", lines: 20), TranscriptEvent(id: "call", kind: "tool", tool: call), reply("after", lines: 20)
        ]))
        await jump("open tool by argument") { chat.find.query = "argument-only"; chat.find.update(chat.history.items, scroll: true) }
        await selectedLine("input only", prefix: "argument-only")
        chat.find.query = "needle"; chat.find.update(chat.history.items, scroll: true)
        await selectedLine("first argument", prefix: "argument-only")
        chat.find.step(1)
        await selectedLine("second argument", prefix: "argument-only", ordinal: 1)
        chat.find.step(1)
        await selectedLine("diff after arguments", prefix: "+change")
        chat.find.step(1)
        await selectedLine("output after diff", prefix: "result")
        chat.find.step(-1)
        await selectedLine("previous detail", prefix: "+change")
        chat.find.close()

        for (place, before, after) in [("middle", 30, 30), ("end", 30, 0), ("start", 0, 3)] {
            let calls = (0..<150).map { index in
                TranscriptEvent(id: "run-\(index)", kind: "tool", tool: TranscriptTool(category: "shell", title: "synthetic \(index)", status: "ok", result: .init(text: index == 120 ? "buried: text" : "done")))
            }
            chat.history.replace(TranscriptPage(session_id: "synthetic-0", events: (0..<before).map { reply("before-\($0)", lines: 3) } + calls + (0..<after).map { reply("after-\($0)", lines: 3) }))
            chat.find.show(chat.history.items)
            await jump("find in a folded run at the \(place)") { chat.find.query = "buried"; chat.find.update(chat.history.items, scroll: true) }
            await selectedLine("match in a folded run at the \(place)", prefix: "buried")
            await jump("close find in a run at the \(place)") { chat.find.close() }
            await expect("run folds after find at the \(place)", { !blank() && !chat.rows.contains { $0.id == "run-120" } }) { "the run stayed open or the transcript is blank" }
            await jump("open run at the \(place)") { chat.history.toggle(ToolRun.key("run-0")) }
            await latest("latest past an open run at the \(place)")
            await jump("fold run at the \(place)") { chat.selectedToolID = ToolRun.key("run-0"); act(.toolToggle) }
            await expect("run folds off screen at the \(place)", { !blank() && !chat.rows.contains { $0.id == "run-120" } }) { "the run stayed open or the transcript is blank" }
        }

        for (place, after) in [("middle", 30), ("end", 0)] {
            let note = TranscriptEvent(id: "note", kind: "thinking", text: reply("note", lines: 200).text)
            chat.history.replace(TranscriptPage(session_id: "synthetic-0", events: (0..<30).map { reply("before-\($0)", lines: 3) } + [note] + (0..<after).map { reply("after-\($0)", lines: 3) }))
            chat.history.toggle("note")
            chat.find.show(chat.history.items)
            await jump("find a tall note at the \(place)") { chat.find.query = "note: Line"; chat.find.update(chat.history.items, scroll: true) }
            await shown("tall note at the \(place)", "note")
            chat.find.close()
            await settle(1.5, "tall note at the \(place)")
            await expect("end of the tall note at the \(place)", {
                if let top = places()["note"], top < -1000 { return true }
                guard let scroll = scroller(), let text = views(MessageTextView.self, in: host).first(where: { $0.string.hasPrefix("note:") }) else { return false }
                let bottom = text.convert(text.bounds, to: scroll.contentView).maxY
                scroll.contentView.scroll(to: NSPoint(x: 0, y: bottom - scroll.contentView.bounds.height / 2))
                scroll.reflectScrolledClipView(scroll.contentView)
                return false
            }) { "the note is at \(places()["note"] ?? .nan)" }
            await jump("show less at the \(place)") { chat.selectedToolID = "note"; act(.toolToggle) }
            let height = scroller()?.contentView.bounds.height ?? 0
            await expect("note folds in view at the \(place)", {
                !blank() && !chat.history.expanded.contains("note") && (places()["note"].map { after > 0 ? abs($0) <= 1.5 : $0 >= -1.5 && $0 < height } ?? false)
            }) { "the folded note is at \(places()["note"] ?? .nan)" }
        }

        func opened(_ id: String) -> Bool { chat.rows.contains { $0.id == id } }
        func printed(_ id: String, _ output: String) -> TranscriptEvent {
            TranscriptEvent(id: id, kind: "tool", tool: TranscriptTool(category: "shell", title: "synthetic", status: "ok", result: .init(text: output)))
        }
        func fill(_ name: String) -> [TranscriptEvent] { (0..<30).map { reply("\(name)-\($0)", lines: 3) } }
        let runs = ["first", "second"].map { name in (0..<6).map { printed("\(name)-\($0)", $0 == 3 ? "target \(name)" : "plain") } }
        chat.history.replace(TranscriptPage(session_id: "synthetic-0", events: fill("before") + runs[0] + fill("between") + runs[1] + fill("after")))
        chat.selectedToolID = "first-3"
        await jump("shortcut opens a run") { act(.toolToggle) }
        await expect("shortcut opens a run", { opened("first-3") }) { "the run stayed folded" }
        await jump("shortcut closes a run") { act(.toolToggle) }
        await expect("shortcut closes a run", { !opened("first-3") && chat.history.expanded.isEmpty }) { "the run stayed open or a call expanded" }

        while let id = chat.history.expanded.first { chat.history.toggle(id) }
        chat.find.show(chat.history.items)
        await jump("find the first of two runs") { chat.find.query = "target"; chat.find.update(chat.history.items, scroll: true) }
        await selectedLine("first of two runs", prefix: "target first")
        await jump("selected match disappears") { chat.history.apply([printed("first-3", "plain")]) }
        await expect("find moves to the other run", { opened("second-3") && !opened("first-3") }) { "the other run did not open" }
        await selectedLine("other run after its match moved", prefix: "target second")
        chat.find.close()

        for calls in [0, 1, 36] {
            let name = "below \(calls) calls"
            let top = (0..<calls).map { printed("top-\($0)", "plain") }
            chat.history.replace(TranscriptPage(session_id: "synthetic-0", events: top + fill("before") + (0..<400 - 36 - calls).map { reply("kept-\($0)", lines: 1) } + runs[1], before: "earlier"))
            chat.find.show(chat.history.items)
            await jump("find a match near the end \(name)") { chat.find.query = "target"; chat.find.update(chat.history.items, scroll: true) }
            await selectedLine("match near the end \(name)", prefix: "target second")
            chat.history.apply([reply("kept-200", lines: 1)].map { var event = $0; event.text = "kept-200: target"; return event })
            await settle(1, "find near the end \(name)")
            await expect("reader reaches the top \(name)", {
                if places()["before-0"] != nil { return true }
                guard let scroll = scroller() else { return false }
                scroll.contentView.scroll(to: .zero)
                scroll.reflectScrolledClipView(scroll.contentView)
                return false
            }) { "the first reply is not on screen" }
            let old: [JSONValue] = (0..<120).map {
                let id = JSONValue.string("old-\($0)")
                return calls == 0 ? .object(["id": id, "kind": .string("assistant"), "text": .string("old-\($0): text")])
                    : .object(["id": id, "kind": .string("tool"), "tool": .object(["title": .string("synthetic"), "status": .string("ok")])])
            }
            (store.cli as? MockCLI)?.useChatResponse("transcript", .success(.object(["session_id": .string("synthetic-0"), "events": .array(old)])))
            chat.history.scrollAnchor = calls == 0 ? "before-0" : calls == 1 ? "top-0" : ToolRun.key("top-0")
            await jump("paging evicts the selected match \(name)") { act(.chatEarlier) }
            await expect("find moves while paging \(name)", { chat.find.current?.event == "kept-200" }) { "the selected match was not evicted" }
            await expect("paging keeps place when find moves \(name)", {
                places()["before-0"].map { calls == 0 ? abs($0) <= 1.5 : (0..<100).contains($0) } ?? false
            }) { "before-0 is at \(places()["before-0"] ?? .nan)" }
            chat.find.close()
        }

        func mark(_ id: String) -> CGRect? {
            guard let clip = scroller()?.contentView, let view = views(RowMarkView.self, in: host).first(where: { $0.id == id }) else { return nil }
            return view.convert(view.bounds, to: clip).offsetBy(dx: 0, dy: -clip.bounds.minY)
        }
        func task(_ steps: Int?, _ status: String = "running") -> TranscriptEvent {
            let progress = steps.map { TranscriptProgress(steps: $0, latest: "synthetic step \($0)", status: status) }
            return TranscriptEvent(id: "agent", kind: "tool", tool: TranscriptTool(category: "task", title: "synthetic agent", status: "ok", progress: progress))
        }
        for (place, row) in [("on screen", "before-29"), ("just above the reader", "after-0"), ("far above the reader", "after-20")] {
            chat.history.replace(TranscriptPage(session_id: "synthetic-0", events: fill("before") + [task(nil)] + fill("after")))
            chat.find.show(chat.history.items)
            await jump("read with an agent \(place)") { chat.find.query = row + ":"; chat.find.update(chat.history.items, scroll: true) }
            await shown("read with an agent \(place)", row)
            chat.find.close()
            if row == "after-0", let clip = scroller()?.contentView, let reader = mark(row) {
                clip.scroll(to: NSPoint(x: 0, y: clip.bounds.minY + reader.minY - 1))
                scroller()?.reflectScrolledClipView(clip)
            }
            await settle(1, "close find with an agent \(place)")
            if row == "after-0", !(mark("agent").map { $0.minY < 0 && $0.maxY > 0 } ?? false) {
                fail("The agent just above the reader was not placed")
            }
            let below = places()["after-0"] ?? .nan
            trace.withLock { $0 = Trace(active: true) }
            for (steps, status) in [(1, "running"), (12, "running"), (13, "ok")] {
                let before = trace.withLock { $0.total.scrolls }
                let stage = "agent \(place) reports \(steps) steps"
                await change(stage) { chat.history.apply([task(steps, status)]) }
                await shown(stage, row)
                let count = trace.withLock { $0.total.scrolls } - before
                if count > (row == "after-0" && steps == 1 ? 1 : 0) { fail("\(stage) scrolled \(count) times") }
                if blank() || !chat.history.browsing { fail("\(stage): the reader lost their place") }
                if row == "before-29" {
                    await expect(stage, { (places()["after-0"] ?? .nan) > below + 10 }) { "the agent's row did not grow for its progress" }
                }
            }
            let work = trace.withLock { value in defer { value = Trace() }; return value.total }
            if work.scrolls > (row == "after-0" ? 1 : 0) { fail("progress of an agent \(place) scrolled the reader \(work.scrolls) times") }
            await latest("latest after an agent \(place)")
        }
        chat.history.replace(TranscriptPage(session_id: "synthetic-0", events: fill("before") + [task(nil)] + fill("after")))
        await latest("latest below an agent")
        for (steps, status) in [(1, "running"), (12, "running"), (13, "ok")] {
            await change("agent above the tail reports \(steps) steps") { chat.history.apply([task(steps, status)]) }
            await pinned("pinned below an agent at \(steps) steps")
        }

        func note(_ words: Int) -> TranscriptEvent { TranscriptEvent(id: "note", kind: "thinking", text: String(repeating: "Synthetic words. ", count: words)) }
        func printing(_ output: String?) -> TranscriptEvent {
            TranscriptEvent(id: "call", kind: "tool", tool: TranscriptTool(category: "shell", title: "synthetic", status: "ok", result: output.map { .init(text: $0) }))
        }
        let updates = [("an agent's progress", [task(nil), task(1), task(12), task(13, "ok"), task(nil)]), ("a note", [note(2), note(30), note(32), note(2)]),
                       ("a call's result", [printing(nil), printing("one line"), printing("one\ntwo\nthree"), printing(nil)])]
        for (name, versions) in updates {
            for showing: CGFloat in [0.5, 10.0, 20.0] {
                let stage = "\(name) with \(showing) points showing above the reader", id = versions[0].id
                chat.history.replace(TranscriptPage(session_id: "synthetic-0", events: fill("before") + [versions[0]] + fill("after")))
                if id == "call" && !chat.history.expanded.contains(id) { chat.history.toggle(id) }
                chat.find.show(chat.history.items)
                await jump("read above \(stage)") { chat.find.query = "before-29:"; chat.find.update(chat.history.items, scroll: true) }
                chat.find.close()
                log.start(stage)
                waiters = []
                defer { finishFrames() }
                for _ in 0..<4 { await frame(host) }
                guard let clip = scroller()?.contentView, let reader = mark("after-0") else { fail("\(stage): the reader is not on screen"); continue }
                clip.scroll(to: NSPoint(x: 0, y: clip.bounds.minY + reader.minY - showing))
                scroller()?.reflectScrolledClipView(clip)
                guard mark(id)?.maxY == showing, mark("after-0")?.minY == showing else {
                    fail("\(stage) missed the requested position, row ends at \(mark(id)?.maxY ?? .nan)")
                    continue
                }
                for _ in 0..<4 { await frame(host) }
                let start = mark("after-0")?.minY ?? .nan
                guard let above = mark(id), above.minY < 0, above.maxY > 0, above.maxY == start,
                      abs(start - showing) <= 1, chat.history.browsing else {
                    fail("\(stage) started with \(mark(id)?.maxY ?? .nan) points showing and the reader at \(start)")
                    continue
                }
                var height = above.height
                trace.withLock { $0 = Trace(active: true) }
                var resized = 0
                for version in versions.dropFirst() {
                    let before = trace.withLock { $0.total.scrolls }
                    beat.withLock { $0 = (clock(), stage) }
                    chat.history.apply([version])
                    for _ in 0..<8 { await frame(host) }
                    let place = mark("after-0")?.minY ?? .nan, next = mark(id)?.height ?? height
                    let budget = abs(next - height) > 1 ? 1 : 0
                    let count = trace.withLock { $0.total.scrolls } - before
                    if count > budget { fail("\(stage) scrolled \(count) times for a height change from \(height) to \(next)") }
                    resized += budget
                    height = next
                    if !(abs(place - start) <= 1 && abs(place - showing) <= 1) || !chat.history.browsing { fail("\(stage) moved the reader from \(start) to \(place)") }
                }
                let work = trace.withLock { value in defer { value = Trace() }; return value.total }
                print("\(stage): \(resized) height changes, \(work.scrolls) scrolls, reader from \(start) to \(mark("after-0")?.minY ?? .nan)")
                if resized == 0 || work.scrolls > resized { fail("\(stage): \(work.scrolls) scrolls for \(resized) height changes") }
            }
        }

        scrollingAboveReader(fail: fail)
        await latest("latest after resizing rows above the reader")
        if chat.history.browsing { fail("Expected to be following before replacing the transcript with a long note") }
        let brief = TranscriptEvent(id: "brief", kind: "thinking", text: "brief: " + String(repeating: "Synthetic words. ", count: 60))
        chat.history.replace(TranscriptPage(session_id: "synthetic-0", events: [brief, reply("next", lines: 60)]))
        func belowNote() -> CGFloat {
            guard let clip = scroller()?.contentView, let next = places()["next"],
                  let note = views(MessageTextView.self, in: host).first(where: { $0.string.hasPrefix("brief:") }) else { return .nan }
            return next - note.convert(note.bounds, to: clip).maxY + clip.bounds.minY
        }
        chat.find.show(chat.history.items)
        await jump("find in a long note") { chat.find.query = "brief:"; chat.find.update(chat.history.items, scroll: true) }
        await shown("find in a long note", "brief")
        if !chat.history.browsing || chat.history.scrollAnchor != brief.id { fail("Find in a long note lost the reading position") }
        let matched = belowNote()
        chat.find.close()
        await expect("show more returns after find", { belowNote() > matched + 10 }) { "the note had \(matched) points below it with a match and \(belowNote()) without" }

        await jump("load before reconciliation") { chat.history.replace(page) }
        chat.find.show(chat.history.items)
        await findTallReply("find after reconciliation") { chat.history.reconcile(tallPage) }

        let retained = reply("retained", lines: 3)
        let origin = TranscriptPage(session_id: "first", events: fill("first") + [retained] + fill("tail") + [tool("toggle")])
        let refetch = TranscriptPage(session_id: "second", events: fill("second") + fill("prefix") + [retained] + fill("end"))
        chat.find.close()
        chat.history.replace(refetch)
        chat.find.show(chat.history.items)
        await jump("read before replacement") { chat.find.query = "retained:"; chat.find.update(chat.history.items, scroll: true) }
        chat.find.close()
        await shown("read before replacement", retained.id)
        if !chat.history.browsing || chat.history.scrollAnchor != retained.id { fail("Missing reading anchor before replacement") }
        await jump("find overrides retained anchor") {
            chat.history.reconcile(origin)
            chat.find.show(chat.history.items)
            chat.find.query = "first-10:"; chat.find.update(chat.history.items, scroll: true)
        }
        await shown("find overrides retained anchor", "first-10")
        chat.find.close()
        await jump("context overrides retained anchor") {
            chat.contextAnchor = "second-10"
            chat.history.reconcile(TranscriptPage(session_id: "third", events: fill("first") + fill("second")))
        }
        await shown("context overrides retained anchor", "second-10")

        enum Reader { case following, reading, find, opening, switching, empty, shrinking }
        let positions: [(Reader, Bool)] = [
            (.following, true), (.following, false),
            (.reading, true), (.reading, false),
            (.find, true), (.find, false),
            (.opening, true), (.switching, false),
            (.empty, true), (.empty, false),
            (.shrinking, false)
        ]
        for (reader, overlap) in positions {
            let stage = "\(reader) \(overlap ? "retained" : "disjoint")"
            let body = reply("chapter", lines: 120)
            let control = printed("disclosure", "detail")
            let rows = fill("start") + [body] + fill("finish") + [control] + [reply("after-tool", lines: 20)]
            let disclosure = reader == .opening
            let mark = disclosure ? "finish-29" : body.id
            var next = overlap ? rows : fill("different") + fill("fresh")
            if reader == .shrinking { next = fill("small") }
            if reader == .following { next.append(reply("last", lines: 4)) }
            let replacement = TranscriptPage(session_id: "replacement", events: next)
            await jump(stage + " setup", .latest) {
                chat.find.close()
                chat.history.reset()
                chat.history.replace(TranscriptPage(session_id: "original", events: rows))
            }
            if reader != .following {
                await jump(stage + " locate") {
                    chat.find.show(chat.history.items)
                    chat.find.query = reader == .find ? "Line 74 of" : mark + ":"
                    chat.find.update(chat.history.items, scroll: true)
                }
                if reader == .find {
                    await selectedLine(stage + " locate", prefix: mark)
                } else {
                    await change(stage + " close find", drainCorrections: true) { chat.find.close() }
                    await shown(stage + " locate", mark)
                    if !disclosure, let scroll = scroller() {
                        let clip = scroll.contentView
                        clip.scroll(to: clip.bounds.offsetBy(dx: 0, dy: 1600).origin)
                        scroll.reflectScrolledClipView(clip)
                        await expect(stage + " browse", { abs((places()[mark] ?? 0) + 1600) <= 1.5 }) { "could not scroll inside the reply" }
                    }
                }
                if (!disclosure && (places()[mark] ?? 0) > -1000) || chat.history.scrollAnchor != mark { fail(stage + " lost the starting position") }
            }
            let offset = places()[mark] ?? .nan
            if reader == .switching {
                await jump(stage + " away", .latest) {
                    store.openTerminal("box-a", "thread-1")
                    chat.history.replace(TranscriptPage(session_id: "other", events: fill("other")))
                }
            }
            if reader == .empty {
                await change(stage + " clear", drainCorrections: true) {
                    chat.history.reconcile(TranscriptPage(session_id: "empty", events: []))
                }
                if !blank() || !places().isEmpty || chat.history.browsing || chat.history.scrollAnchor != nil {
                    fail(stage + " retained a row after clearing")
                }
            }
            let unchanged = overlap && (reader == .reading || reader == .find)
            trace.withLock { $0 = Trace(active: unchanged) }
            let keepPosition = unchanged || disclosure
            await jump(stage, keepPosition ? .standard : .latest) {
                if reader == .switching { store.openTerminal("box-a", "thread-0") }
                if disclosure {
                    chat.selectedToolID = control.id
                    act(.toolToggle)
                    if !chat.history.expanded.contains(control.id) { fail(stage + " failed to toggle") }
                }
                chat.history.reconcile(replacement)
            }
            let work = trace.withLock { value in defer { value = Trace() }; return value.total }
            if unchanged && work.scrolls != 0 { fail("\(stage) issued \(work.scrolls) scrolls on an unchanged viewport") }
            if keepPosition {
                let moved = places()[mark] ?? .nan
                if !(abs(moved - offset) <= 1.5) || (!disclosure && !chat.history.browsing) {
                    fail("\(stage) moved \(mark) from \(offset) to \(moved)")
                }
                if reader == .find { await selectedLine(stage, prefix: mark) }
            }
            if disclosure { await latest(stage + " return to latest") }
        }

        let copy = fill("copy") + [tool("copy-tool")]
        await jump("load before selecting text", .latest) { chat.history.replace(TranscriptPage(session_id: "copy", events: copy)) }
        func selectedReply() -> MessageTextView? { views(MessageTextView.self, in: host).first { $0.string.hasPrefix("copy-29:") } }
        let selection = NSRange(location: 0, length: 4)
        guard let text = selectedReply(), window.makeFirstResponder(text), window.firstResponder === text else {
            preconditionFailure("The selected reply could not take focus")
        }
        text.setSelectedRange(selection)
        await jump("reconnect while copying", .latest) {
            chat.history.reconcile(TranscriptPage(session_id: "copy", events: copy + [reply("added", lines: 1)]))
        }
        if window.firstResponder !== text || selectedReply() !== text || text.selectedRange() != selection { fail("Reconnect lost text focus or selection") }
        NotificationCenter.default.post(name: focusTool, object: "copy-tool")
        func toolFocused() -> Bool { ShellState.shared.chatToolFocused && chat.selectedToolID == "copy-tool" }
        await expect("focus disclosure", toolFocused) { "The disclosure did not take focus" }
        let responder = window.firstResponder
        await jump("reconnect with focused disclosure", .latest) {
            chat.history.reconcile(TranscriptPage(session_id: "copy", events: copy + [reply("added", lines: 1), reply("extra", lines: 1)]))
        }
        if !toolFocused() || window.firstResponder !== responder { fail("Reconnect lost disclosure focus") }

        window.contentView = NSView()
        await turn("unmount")
        for failure in try log.failures() { fail(failure) }
        print("Jump to Latest: \(latestJumps)")
        guard !failed else { _exit(1) }
        print("Chat layout checks passed: \(changes) changes settled, at most \(busiest) passes each; \(jumps)")
    }
}
