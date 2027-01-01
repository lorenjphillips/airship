import AppKit
import SwiftUI
import Synchronization

private struct LayoutHost: View {
    let store: AirshipStore
    var body: some View {
        Group {
            if let term = store.terminal, !store.showsTerminal(term) { ChatPane(term: term, chat: store.chat) }
            else { Color.clear }
        }.environment(store)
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
    final class RowMarkView: NSView {}
    struct RowMark: NSViewRepresentable {
        func makeNSView(context: Context) -> RowMarkView { RowMarkView() }
        func updateNSView(_ view: RowMarkView, context: Context) {}
    }

    static let passes = Mutex([String]())
    static let beat = Mutex((used: clock(), stage: "launch"))
    static let passLimit = 300, stallLimit = 8.0
    static let blankLimit = Duration.milliseconds(500)

    struct JumpVisibility {
        private var blankSince: ContinuousClock.Instant?
        private(set) var visibleSince: ContinuousClock.Instant?
        private(set) var longestBlank = Duration.zero

        mutating func observe(blank: Bool, at now: ContinuousClock.Instant) {
            if let blankSince { longestBlank = max(longestBlank, now - blankSince) }
            blankSince = blank ? blankSince ?? now : nil
            visibleSince = blank ? nil : visibleSince ?? now
        }
    }

    static func checkBlankTiming() {
        let start = ContinuousClock.now
        var jump = JumpVisibility()
        jump.observe(blank: false, at: start)
        jump.observe(blank: true, at: start + .seconds(2))
        jump.observe(blank: false, at: start + .milliseconds(2400))
        jump.observe(blank: true, at: start + .milliseconds(2450))
        jump.observe(blank: false, at: start + .milliseconds(2750))
        precondition(jump.longestBlank == .milliseconds(400))
        jump.observe(blank: true, at: start + .seconds(3))
        jump.observe(blank: true, at: start + .milliseconds(3501))
        precondition(jump.longestBlank > blankLimit)
    }

    static func sample(_ geometry: ScrollGeometry) {
        let line = String(format: "%.0f/%.0f/%.0f", geometry.contentOffset.y, geometry.contentSize.height, geometry.containerSize.height)
        passes.withLock { $0.append(line) }
    }

    static func watch() {
        Thread.detachNewThread {
            while true {
                Thread.sleep(forTimeInterval: 0.1)
                let last = beat.withLock { $0 }
                guard Double(clock() - last.used) / Double(CLOCKS_PER_SEC) > stallLimit else { continue }
                print("FAIL: main thread spent over \(stallLimit) s in one turn at \(last.stage): " + passes.withLock { $0.suffix(8).joined(separator: " ") })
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

    @MainActor static func main() async throws {
        checkBlankTiming()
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
        let host = NSHostingView(rootView: LayoutHost(store: store))
        window.contentView = host
        defer { window.contentView = NSView(); window.close() }
        watch()

        var failures: [String] = [], changes = 0, busiest = 0
        func turn(_ stage: String) async {
            beat.withLock { $0 = (clock(), stage) }
            try? await Task.sleep(for: .milliseconds(1))
            host.layoutSubtreeIfNeeded()
        }
        func settle(_ seconds: Double, _ stage: String) async {
            let end = Date().addingTimeInterval(seconds)
            repeat { await turn(stage) } while Date() < end
        }
        func change(_ stage: String, _ action: () -> Void) async {
            passes.withLock { $0 = [] }
            beat.withLock { $0 = (clock(), stage) }
            var quiet = 0, total = 0, tail: [String] = []
            action()
            repeat {
                await turn(stage)
                let seen = passes.withLock { values in defer { values = [] }; return values }
                quiet = seen.isEmpty ? quiet + 1 : 0
                if !seen.isEmpty { total += seen.count; tail = (tail + seen).suffix(6) }
            } while quiet < 12 && total <= passLimit
            changes += 1
            busiest = max(busiest, total)
            if total > passLimit { failures.append("\(stage): layout never settled, offset/content/viewport " + tail.joined(separator: " ")) }
        }
        func expect(_ stage: String, _ condition: () -> Bool, _ detail: () -> String) async {
            let end = Date().addingTimeInterval(3)
            var since: Date?
            while Date() < end {
                await turn(stage)
                since = condition() ? since ?? Date() : nil
                if let since, Date().timeIntervalSince(since) > 0.1 { return }
            }
            failures.append(stage + ": " + detail())
        }
        func resize(_ height: Int) { window.setContentSize(NSSize(width: 900, height: height)) }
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
        func waitForLayout(_ stage: String, _ action: () -> Void, visible: @escaping @MainActor () -> Bool) async -> Duration {
            let ready = FixtureEvent()
            var visibility = JumpVisibility()
            var lastGeometry: String?
            var changed = ContinuousClock.now
            @MainActor func observe() {
                let empty = !visible()
                let now = ContinuousClock.now
                visibility.observe(blank: empty, at: now)
                let geometry = passes.withLock { $0.last }
                if geometry != lastGeometry {
                    changed = now
                    lastGeometry = geometry
                }
                if let since = visibility.visibleSince, now - max(since, changed) >= .milliseconds(80) {
                    ready.signal()
                }
            }
            let observer = CFRunLoopObserverCreateWithHandler(nil, CFRunLoopActivity.beforeWaiting.rawValue, true, Int.max) { _, _ in
                MainActor.assumeIsolated { observe() }
            }
            CFRunLoopAddObserver(CFRunLoopGetMain(), observer, .commonModes)
            let frames = Task { @MainActor in
                while !Task.isCancelled { await turn(stage) }
            }
            defer {
                frames.cancel()
                CFRunLoopObserverInvalidate(observer)
            }
            beat.withLock { $0 = (clock(), stage) }
            action()
            await ready.wait("stable rows at \(stage)")
            return visibility.longestBlank
        }
        var jumps = 0, longestBlank = Duration.zero
        func jump(_ stage: String, _ action: () -> Void) async {
            jumps += 1
            let duration = await waitForLayout(stage, action, visible: { !blank() })
            longestBlank = max(longestBlank, duration)
            if duration > blankLimit { failures.append("\(stage): blank for \(duration), limit \(blankLimit)") }
        }
        func pinned(_ stage: String) async { await expect(stage, { abs(gap()) <= 13 }) { "\(gap()) points from the bottom" } }
        func held(_ stage: String, _ action: () -> Void) async {
            guard let mark = places().first else { failures.append(stage + ": no reply on screen"); return }
            action()
            await settle(0.15, stage)
            await expect(stage, { places()[mark.key].map { abs($0 - mark.value) <= 1.5 } ?? false }) { "\(mark.key) moved from \(mark.value) to \(places()[mark.key] ?? .nan)" }
        }

        func shown(_ stage: String, _ row: String) async {
            await expect(stage, { places()[row].map { abs($0) <= 1.5 } ?? false }) { "\(row) is at \(places()[row] ?? .nan), not the top" }
        }

        var page = TranscriptPage(session_id: "synthetic-0", events: (0..<120).map { $0 % 3 == 1 ? tool("row-\($0)") : reply("row-\($0)", lines: 1 + $0 * 7919 % 8) })
        page.before = "earlier"
        chat.history.replace(page)
        act(.chatLatest)
        await pinned("pinned after load")
        chat.history.apply([reply("row-120", lines: 3), tool("row-121"), reply("row-122", lines: 4)])
        await pinned("pinned after live events")
        chat.history.apply([reply("row-122", lines: 12)])
        await pinned("pinned while a reply grows")
        for height in [460, 1040, 520, 900, 640] { resize(height); await pinned("pinned at height \(height)") }
        chat.ended = true
        await pinned("pinned above a notice")
        chat.ended = false
        await pinned("pinned after the notice")

        chat.find.show(chat.history.items); chat.find.query = "row-60:"; chat.find.update(chat.history.items, scroll: true)
        await shown("find", "row-60")
        chat.find.close()
        await settle(0.1, "find closes")
        await held("browsing above a notice") { chat.ended = true }
        await held("browsing after the notice") { chat.ended = false }
        await held("browsing during live events") { chat.history.apply([reply("row-123", lines: 9)]) }
        let earlier: [JSONValue] = (0..<40).map { .object(["id": .string("early-\($0)"), "kind": .string("assistant"), "text": .string(String(repeating: "words ", count: 1 + $0 * 31 % 60))]) }
        (store.cli as? MockCLI)?.useChatResponse("transcript", .success(.object(["session_id": .string("synthetic-0"), "events": .array(earlier)])))
        chat.history.scrollAnchor = "row-60"
        act(.chatEarlier)
        await expect("paging", { chat.history.items.first?.id == "early-0" }) { "earlier messages did not load" }
        await shown("paging keeps place", "row-60")

        let table = "| Step | Result | Notes |\n| --- | --- | --- |\n" + String(repeating: "| Check | Complete | Synthetic result with several words |\n", count: 100)
        let events = (0..<400).map { index in
            index % 20 == 17 ? TranscriptEvent(id: "table-\(index)", kind: "assistant", text: table) : tool("tool-\(index)")
        }
        await change("open session with tables") {
            resize(520)
            store.openTerminal("box-a", "thread-1")
            chat.history.replace(TranscriptPage(session_id: "synthetic-1", events: events, before: "earlier"))
        }
        await pinned("latest after tables")
        guard let target = store.terminal else { preconditionFailure("No table session") }
        await change("held queue and failed transcript page") {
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
        act(.chatLatest)
        await pinned("jump to latest")
        if chat.history.browsing { failures.append("jump to latest left the transcript browsing") }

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
            await jump(name + " load") { chat.history.replace(page) }
            let target = Int.random(in: 0..<rows, using: &random) / period * period
            await jump(name + " find \(target)") { chat.find.query = "jump-\(shape)-\(target):"; chat.find.update(chat.history.items, scroll: true) }
            let earlier: [JSONValue] = (0..<40).map { .object(["id": .string("early-\(shape)-\($0)"), "kind": .string("assistant"), "text": .string(String(repeating: "words ", count: 1 + $0 * 31 % 60))]) }
            (store.cli as? MockCLI)?.useChatResponse("transcript", .success(.object(["session_id": .string("synthetic-0"), "events": .array(earlier)])))
            await jump(name + " earlier") { act(.chatEarlier) }
            await jump(name + " latest") { act(.chatLatest) }
            await pinned(name + " after latest")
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
        guard let thread = store.terminal else { preconditionFailure("No chat for tall reply") }
        await change("unmount random transcript") { store.terminalModes[thread.id] = true }
        let mounting = ContinuousClock.now
        _ = await waitForLayout("mount tall reply", {
            chat.history.replace(TranscriptPage(session_id: "synthetic-0", events: [reply("above", lines: 40), longReply, reply("below", lines: 3)]))
            chat.history.browse()
            store.terminalModes[thread.id] = false
        }, visible: { places()["above"] != nil && !blank() })
        print("Tall reply fixture ready in \(mounting.duration(to: .now))")
        chat.find.query = tall + ":"; chat.find.update(chat.history.items, scroll: true)
        await shown("tall reply", tall)
        chat.history.scrollAnchor = tall
        chat.find.update(chat.history.items, scroll: true)
        for _ in 0..<60 where failures.isEmpty {
            await turn("tall reply")
            if !(places()[tall].map { abs($0) <= 1.5 } ?? false) { failures.append("tall reply: a reply that fills the screen was treated as blank") }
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

        for failure in failures { print("FAIL: " + failure) }
        fflush(stdout)
        guard failures.isEmpty else { _exit(1) }
        print("Chat layout checks passed: \(changes) changes settled, at most \(busiest) passes each; \(jumps) jumps had a longest blank interval of \(longestBlank)")
    }
}
