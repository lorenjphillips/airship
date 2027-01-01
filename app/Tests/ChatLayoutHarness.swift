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
    final class RowMarkView: NSView {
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
        func makeNSView(context: Context) -> RowMarkView { RowMarkView() }
        func updateNSView(_ view: RowMarkView, context: Context) {}
    }

    static let passes = Mutex([String]())
    static let beat = Mutex((used: clock(), stage: "launch"))
    static let passLimit = 300, stallLimit = 8.0, blankLimit = 0.5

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

    @MainActor static func main() async throws {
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
            if total > passLimit { fail("\(stage): layout never settled, offset/content/viewport " + tail.joined(separator: " ")) }
        }
        func expect(_ stage: String, _ condition: () -> Bool, _ detail: () -> String) async {
            let end = Date().addingTimeInterval(3)
            var since: Date?
            while Date() < end {
                await turn(stage)
                since = condition() ? since ?? Date() : nil
                if let since, Date().timeIntervalSince(since) > 0.1 { return }
            }
            fail(stage + ": " + detail())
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
        var jumps = 0, longestBlank = 0.0
        func jump(_ stage: String, _ action: () -> Void) async {
            let start = Date()
            var shownSince: Date?, lastBlank = start
            action()
            while Date().timeIntervalSince(shownSince ?? Date()) < 0.08 {
                await turn(stage)
                if blank() { shownSince = nil; lastBlank = Date() } else { shownSince = shownSince ?? Date() }
                if Date().timeIntervalSince(start) > blankLimit + 0.08 { break }
            }
            jumps += 1
            longestBlank = max(longestBlank, lastBlank.timeIntervalSince(start))
            if lastBlank.timeIntervalSince(start) > blankLimit { fail("\(stage): no rows on screen after \(blankLimit) s") }
        }
        func pinned(_ stage: String) async { await expect(stage, { abs(gap()) <= 13 }) { "\(gap()) points from the bottom" } }
        func held(_ stage: String, _ action: () -> Void) async {
            guard let mark = places().first else { fail(stage + ": no reply on screen"); return }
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
        let agent = TranscriptEvent(id: "agent", kind: "tool", tool: TranscriptTool(category: "task", title: "synthetic agent", status: "running"))
        chat.history.apply([agent])
        await pinned("pinned above an agent")
        let plain = scroller()?.documentView?.frame.height ?? .nan
        var busy = agent
        busy.tool?.progress = TranscriptProgress(steps: 12, latest: "synthetic step", status: "running")
        chat.history.apply([busy])
        await expect("agent progress line", { (scroller()?.documentView?.frame.height ?? .nan) > plain + 10 }) { "the row did not grow for its progress" }
        await pinned("pinned while an agent reports progress")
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
            openRuns()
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
        if chat.history.browsing { fail("jump to latest left the transcript browsing") }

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
        chat.history.replace(TranscriptPage(session_id: "synthetic-0", events: [reply("above", lines: 3), longReply, reply("below", lines: 3)]))
        chat.find.query = tall + ":"; chat.find.update(chat.history.items, scroll: true)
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
            await jump("latest past an open run at the \(place)") { act(.chatLatest) }
            await pinned("latest past an open run at the \(place)")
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
        let matched = belowNote()
        chat.find.close()
        await expect("show more returns after find", { belowNote() > matched + 10 }) { "the note had \(matched) points below it with a match and \(belowNote()) without" }

        guard !failed else { _exit(1) }
        print("Chat layout checks passed: \(changes) changes settled, at most \(busiest) passes each; \(jumps) jumps showed rows within \(Int(longestBlank * 1000)) ms")
    }
}
