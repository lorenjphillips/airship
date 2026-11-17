import AppKit
import SwiftUI
import Darwin
import Synchronization

@MainActor private struct RenderHost: View {
    let store: AirshipStore
    let listings: ExplorerListings
    let expanded: Set<String>
    var lifecycle = false
    @FocusState private var filter: Bool
    var body: some View {
        NavigationSplitView {
            SidebarView(filterFocus: $filter).navigationSplitViewColumnWidth(250)
        } detail: {
            HStack(spacing: 0) {
                if let term = store.terminal {
                    if lifecycle { UnitWorkspace(term: term) }
                    else if store.showsTerminal(term) { TerminalPane(term: term) }
                    else { ChatPane(term: term, chat: store.chat) }
                }
                ExplorerPane(listings: listings, expanded: expanded).frame(width: 260)
            }
        }.environment(store)
    }
}

@MainActor private struct RenderingNavigation: View {
    let store: AirshipStore
    let listings: ExplorerListings
    let expanded: Set<String>
    @FocusState private var filter: Bool
    var body: some View {
        NavigationSplitView {
            SidebarView(filterFocus: $filter).navigationSplitViewColumnWidth(250)
        } detail: {
            ExplorerPane(listings: listings, expanded: expanded).frame(width: 260)
        }.environment(store)
    }
}

private final class RenderingListingGate: Sendable {
    private let condition = NSCondition()
    private let held = Mutex(false)
    func pause() { condition.lock(); held.withLock { $0 = true }; condition.unlock() }
    func resume() { condition.lock(); held.withLock { $0 = false }; condition.broadcast(); condition.unlock() }
    func wait() {
        condition.lock()
        defer { condition.unlock() }
        let deadline = Date().addingTimeInterval(5)
        while held.withLock({ $0 }) { precondition(condition.wait(until: deadline), "listing gate timed out") }
    }
}

@MainActor private final class RenderingRunner: CLIRunner {
    nonisolated let path: String? = nil
    var sessions: [String: String] = [:]
    var hold = false
    var pending: [UUID: (CheckedContinuation<Envelope, Never>, Envelope)] = [:]
    var calls = 0
    func run(_ args: [String], host: String?, timeout: TimeInterval?) async -> Envelope {
        guard args.first == "transcript", args.count > 1 else { return .success() }
        calls += 1
        let events = (0..<400).map { index -> TranscriptEvent in
            var event = RenderingHarness.event(index)
            event.id = args[1] + "-" + event.id
            return event
        }
        let values = try! JSONDecoder().decode([JSONValue].self, from: JSONEncoder().encode(events))
        let result = Envelope.success(.object(["session_id": .string(sessions[args[1]] ?? "synthetic-0"), "events": .array(values)]))
        if hold {
            let id = UUID()
            return await withTaskCancellationHandler {
                await withCheckedContinuation { continuation in
                    if Task.isCancelled { continuation.resume(returning: .local("cancelled", "Synthetic read cancelled")) }
                    else { pending[id] = (continuation, result) }
                }
            } onCancel: {
                Task { @MainActor in
                    if let (continuation, _) = self.pending.removeValue(forKey: id) { continuation.resume(returning: .local("cancelled", "Synthetic read cancelled")) }
                }
            }
        }
        return result
    }
    func release() {
        hold = false
        let waiting = pending.values
        pending.removeAll()
        for (continuation, result) in waiting { continuation.resume(returning: result) }
    }
    nonisolated func spawnDetached(_ args: [String], host: String?, log: String) -> Envelope { preconditionFailure("rendering must not spawn processes") }
}

@main struct RenderingHarness {
    @MainActor static var failures: [String] = []
    @MainActor static var metrics: [String: [Double]] = [:]
    @MainActor static var samples = 0
    @MainActor static weak var scrollTarget: NSScrollView?
    @MainActor static var window: NSWindow!
    @MainActor static var store: AirshipStore!

    @MainActor static func check(_ value: Bool, _ message: String) {
        if !value && !failures.contains(message) { failures.append(message); print("FAIL: " + message) }
    }

    @MainActor static func views<T: NSView>(_ type: T.Type, in root: NSView? = nil) -> [T] {
        guard let root = root ?? window.contentView else { return [] }
        return (root as? T).map { [$0] } ?? [] + root.subviews.flatMap { views(type, in: $0) }
    }

    @MainActor static func settle(_ seconds: Double = 0.025) async {
        let end = Date().addingTimeInterval(seconds)
        repeat {
            try? await Task.sleep(for: .milliseconds(2))
            window.contentView?.layoutSubtreeIfNeeded()
            window.displayIfNeeded()
        } while Date() < end
    }

    static func threadCPU() -> Double {
        let thread = mach_thread_self()
        defer { mach_port_deallocate(mach_task_self_, thread) }
        var info = thread_basic_info_data_t()
        var count = mach_msg_type_number_t(MemoryLayout<thread_basic_info_data_t>.size / MemoryLayout<integer_t>.size)
        let result = withUnsafeMutablePointer(to: &info) { pointer in
            pointer.withMemoryRebound(to: integer_t.self, capacity: Int(count)) { thread_info(thread, thread_flavor_t(THREAD_BASIC_INFO), $0, &count) }
        }
        guard result == KERN_SUCCESS else { return 0 }
        return Double(info.user_time.seconds + info.system_time.seconds) + Double(info.user_time.microseconds + info.system_time.microseconds) / 1_000_000
    }

    @MainActor static func measure(_ name: String, _ action: () -> Void) async {
        let cpu = threadCPU()
        let start = CACurrentMediaTime()
        action()
        await settle()
        metrics[name + ".main_ms", default: []].append((threadCPU() - cpu) * 1000)
        metrics[name + ".wall_ms", default: []].append((CACurrentMediaTime() - start) * 1000)
    }

    @MainActor static func mount<V: View>(_ root: V) async {
        window.contentView = NSView()
        await settle()
        window.contentView = NSHostingView(rootView: root)
        await settle(0.5)
    }

    @MainActor static func ready(_ stage: String) async {
        await settle()
        let deadline = Date().addingTimeInterval(3)
        let expected = store.terminal.flatMap { store.unitForDisplay($0)?.session_id }
        while (store.chat.loading || store.chat.history.items.count != 400 || store.chat.history.session != expected) && Date() < deadline { await settle(0.01) }
        if store.chat.history.items.count != 400 || store.chat.history.session != expected {
            print("NOT READY", stage, "rows", store.chat.history.items.count, "loading", store.chat.loading, "session", store.chat.history.session as Any, "expected", expected as Any, "failure", store.chat.failure?.error?.code as Any)
        }
        await settle()
    }

    @MainActor static func chatScroll() -> NSScrollView? {
        views(MessageTextView.self).first?.enclosingScrollView ?? views(NSScrollView.self).first {
            $0.frame.width > 400 && $0.frame.height > 200 && !($0.documentView is NSTextView) && !($0.documentView is NSTableView)
        }
    }

    @MainActor static func inspect(_ stage: String, chat: Bool = true) {
        samples += 1
        if chat && !store.chat.history.items.isEmpty {
            let texts = views(MessageTextView.self)
            let visible = texts.filter { !$0.isHiddenOrHasHiddenAncestor && $0.visibleRect.intersects($0.bounds) && !$0.string.isEmpty }
            check(!visible.isEmpty, "blank chat: " + stage)
            if visible.isEmpty, let scroll = chatScroll() { print("BLANK GEOMETRY", stage, scroll.contentView.bounds, scroll.documentView?.frame as Any, "model", store.chat.history.items.count) }
            if let scroll = chatScroll(), let document = scroll.documentView {
                let bounds = scroll.contentView.bounds
                check(bounds.minY.isFinite && document.frame.height.isFinite, "nonfinite chat offset: " + stage)
                check(bounds.intersects(document.bounds), "chat offset outside document: " + stage)
                metrics["chat.visible", default: []].append(Double(visible.count))
            } else { check(false, "missing chat scroll: " + stage) }
            check(visible.contains { text in
                guard let layout = text.layoutManager, let container = text.textContainer else { return false }
                return layout.glyphRange(forBoundingRect: text.visibleRect, in: container).length > 0
            }, "chat viewport has no glyphs: " + stage)
            for text in visible {
                check(text.frame.height > 0 && text.frame.width > 0, "empty text frame: " + stage)
            }
        }
        for table in views(NSTableView.self) where table.numberOfRows > 0 {
            guard let scroll = table.enclosingScrollView else { continue }
            let range = table.rows(in: table.visibleRect)
            check(range.length > 0, "blank table: " + stage)
            check(range.length < 80, "unbounded visible table rows: " + stage)
            check(abs(scroll.contentView.bounds.minX + scroll.contentInsets.left) <= 1, "horizontal table drift: \(scroll.contentView.bounds.minX), inset \(scroll.contentInsets.left): " + stage)
            if range.location != NSNotFound {
                for row in range.location..<min(table.numberOfRows, NSMaxRange(range)) {
                    check(table.rect(ofRow: row).height > 0, "zero row: " + stage)
                    check(table.rowView(atRow: row, makeIfNecessary: false) != nil, "missing visible table row: " + stage)
                }
            }
        }
    }

    @MainActor static func scroll(_ view: NSScrollView, delta: Int32) {
        scrollTarget = view
        let center = view.convert(NSPoint(x: view.bounds.midX, y: view.bounds.midY), to: nil)
        if let event = CGEvent(scrollWheelEvent2Source: nil, units: .pixel, wheelCount: 1, wheel1: delta, wheel2: 0, wheel3: 0) {
            event.setIntegerValueField(.eventTargetUnixProcessID, value: Int64(getpid()))
            event.setIntegerValueField(.mouseEventWindowUnderMousePointer, value: Int64(window.windowNumber))
            event.setIntegerValueField(.mouseEventWindowUnderMousePointerThatCanHandleThisEvent, value: Int64(window.windowNumber))
            let point = window.convertPoint(toScreen: center)
            event.location = CGPoint(x: point.x, y: (NSScreen.main?.frame.height ?? 0) - point.y)
            if let native = NSEvent(cgEvent: event) {
                NSApp.postEvent(native, atStart: false)
            }
        }
    }

    static func event(_ index: Int, delta: Int = 0) -> TranscriptEvent {
        let paragraph = String(repeating: "Synthetic rendering content with **emphasis**, `code`, and a [link](https://example.com). ", count: index % 5 + 1)
        let text = "Message \(index) revision \(delta)\n\n" + paragraph + (index % 4 == 0 ? "\n\n| Column | Value |\n| --- | --- |\n| Alpha | one |\n| Beta | two |\n\n```swift\n" + String(repeating: "let value = \"synthetic\"\n", count: 12) + "```\n" : "") + String(repeating: " streaming", count: delta % 40)
        return TranscriptEvent(id: "event-\(index)", kind: index % 7 == 0 ? "user" : "assistant", text: text)
    }

    @MainActor static func run() async throws {
        let env = ProcessInfo.processInfo.environment
        precondition(env["AIRSHIP_TEST_NO_SERVICES"] == "1" && env["AIRSHIP_TEST_CONTAINED"] == "1")
        let runner = RenderingRunner()
        store = AirshipStore(env: ["AIRSHIP_MOCK": "1", "AIRSHIP_PREVIEW": "1", "AIRSHIP_THREAD_MODE": "chat"], runner: runner, feedsEnabled: false)
        store.inventory = [InventoryHost(id: "box-a", local: true)]
        let home = NSHomeDirectory()
        var units = (0..<800).map { Unit(name: "thread-\($0)", runtime: "codex", activity: "idle", session_id: "synthetic-\($0)", dir: home) }
        store.frames["box-a"] = HostStatus(id: "box-a", units: units)
        store.openTerminal("box-a", "thread-0")
        store.chat.close()
        store.explorerOpen = true
        store.connection = .connected; store.feedUp = true
        let filesPerFolder = Int(env["AIRSHIP_RENDER_FILES"] ?? "200") ?? 200
        let folders = (0..<100).map { home + "/folder-\($0)" }
        let entries = Dictionary(uniqueKeysWithValues: folders.map { path in
            (path, (0..<filesPerFolder).map { FileEntry(name: "file-\($0).swift", path: path + "/file-\($0).swift", isDir: false) })
        })
        let rootEntries = folders.map { FileEntry(name: ($0 as NSString).lastPathComponent, path: $0, isDir: true) }
        let listingGate = RenderingListingGate()
        func makeListings() async throws -> ExplorerListings {
            let model = ExplorerListings { path, _, _ in
                listingGate.wait()
                return path == home ? rootEntries : entries[path] ?? []
            }
            model.configure(.init(root: home, hidden: false, cwd: home), directories: [home] + folders)
            let deadline = Date().addingTimeInterval(10)
            while model.children.count < 101 && Date() < deadline { try await Task.sleep(for: .milliseconds(2)) }
            check(model.children.count == 101, "explorer fixture did not load")
            return model
        }
        var listings = try await makeListings()
        for batch in 0..<10 { store.chat.history.apply((batch * 300..<(batch + 1) * 300).map { event($0) }) }
        check(store.chat.history.items.count == 3000, "fixture did not retain 3000 rows")
        let firstRender = CACurrentMediaTime()
        window = NSWindow(contentRect: NSRect(x: 50, y: 50, width: 1400, height: 850), styleMask: [.titled, .closable, .resizable], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.contentView = NSHostingView(rootView: RenderHost(store: store, listings: listings, expanded: Set(folders)))
        window.makeKeyAndOrderFront(nil)
        metrics["mount.wall_ms"] = [(CACurrentMediaTime() - firstRender) * 1000]
        await settle(3)
        metrics["first_render.wall_ms"] = [(CACurrentMediaTime() - firstRender) * 1000]
        inspect("initial")
        print("initial tables", views(NSTableView.self).map(\.numberOfRows), "texts", views(MessageTextView.self).count)
        if let scroll = chatScroll() { print("INITIAL CHAT", scroll.contentView.bounds, scroll.documentView?.frame as Any) }
        let ids = store.chat.history.items.map(\.id)
        let stableTextViews = Dictionary(uniqueKeysWithValues: views(MessageTextView.self).filter { $0.string.hasPrefix("Message ") && !$0.string.hasPrefix("Message 2999 ") }.map { ($0.string, ObjectIdentifier($0)) })
        let quick = env["AIRSHIP_RENDER_QUICK"] == "1"
        for i in 1...(quick ? 12 : 80) {
            await measure("chat.delta") { store.chat.history.apply([event(2999, delta: i)]) }
            inspect("delta-\(i)")
            check(views(MessageTextView.self).contains { $0.visibleRect.intersects($0.bounds) && $0.string.hasPrefix("Message 2999 revision \(i)\n") }, "stream did not render revision \(i) in the viewport")
        }
        check(store.chat.history.items.map(\.id) == ids, "stream changed row identities")
        for view in views(MessageTextView.self) {
            if let identity = stableTextViews[view.string] { check(identity == ObjectIdentifier(view), "stream replaced an unchanged text view") }
        }
        print("stream complete")
        for width in [1100.0, 1400.0] {
            await measure("chat.resize_bottom") { window.setContentSize(NSSize(width: width, height: width == 1100 ? 600 : 850)) }
            inspect("bottom-resize-\(Int(width))")
            await settle(0.1)
            inspect("bottom-resize-settled-\(Int(width))")
        }
        let chatOffset = chatScroll()?.contentView.bounds.minY
        var chatMoved = false
        for i in 0..<(quick ? 12 : 60) {
            if let scroll = chatScroll() {
                await measure("chat.scroll") { self.scroll(scroll, delta: i < (quick ? 6 : 30) ? 380 : -380) }
                inspect("chat-scroll-\(i)")
                if let chatOffset { chatMoved = chatMoved || abs(scroll.contentView.bounds.minY - chatOffset) > 100 }
                store.chat.history.apply([event(2999, delta: i + 90)])
                await settle()
                inspect("scrolled-delta-\(i)")
            }
        }
        check(chatMoved, "chat did not receive scroll events")
        print("chat scroll complete")
        for i in 0..<(quick ? 8 : 30) {
            await measure("status") {
                units[0].activity = i % 2 == 0 ? "working" : "idle"
                store.frames["box-a"] = HostStatus(id: "box-a", units: units)
            }
            inspect("status-\(i)")
        }
        for table in views(NSTableView.self) {
            guard let scroll = table.enclosingScrollView else { continue }
            let kind = table.convert(table.bounds, to: nil).minX > 500 ? "explorer" : "sidebar"
            let startOffset = scroll.contentView.bounds.minY
            var moved = false
            for i in 0..<(quick ? 12 : 100) {
                await measure(kind + ".scroll") { self.scroll(scroll, delta: i < (quick ? 6 : 50) ? -560 : 560) }
                inspect(kind + "-scroll-\(i)")
                moved = moved || abs(scroll.contentView.bounds.minY - startOffset) > 100
            }
            check(moved, kind + " did not receive scroll events")
            table.scrollRowToVisible(table.numberOfRows / 2)
            await settle(0.1)
            let offset = scroll.contentView.bounds.minY
            let firstRow = table.rows(in: table.visibleRect).location
            units[0].reason = "Synthetic status update while browsing"
            store.frames["box-a"] = HostStatus(id: "box-a", units: units)
            listings.refresh()
            await settle(0.1)
            check(abs(scroll.contentView.bounds.minY - offset) < 1 && table.rows(in: table.visibleRect).location == firstRow, kind + " status/refresh moved the viewport")
            inspect(kind + "-scrolled-status")
        }
        if let sidebar = views(NSTableView.self).first(where: { $0.convert($0.bounds, to: nil).minX < 300 }) {
            let key = RowID.unit(host: "box-a", name: "thread-799").key
            for scroller in ShellState.shared.panel.scrollers.values { scroller(key) }
            await settle(0.4)
            if let index = SidebarTree.order(store).firstIndex(of: key) {
                let row = index + sidebar.numberOfRows - units.count
                let deadline = Date().addingTimeInterval(3)
                while !NSLocationInRange(row, sidebar.rows(in: sidebar.visibleRect)) && Date() < deadline { await settle() }
                check(NSLocationInRange(row, sidebar.rows(in: sidebar.visibleRect)), "sidebar scroll-to identity failed: \(row), \(sidebar.rows(in: sidebar.visibleRect))")
            }
        }
        if let explorer = views(NSTableView.self).first(where: { $0.convert($0.bounds, to: nil).minX > 500 }) {
            let count = explorer.numberOfRows
            explorer.scrollRowToVisible(1)
            explorer.selectRowIndexes(IndexSet(integer: 1), byExtendingSelection: false)
            window.makeFirstResponder(explorer)
            await settle()
            for (code, scalar, expected) in [(UInt16(123), NSLeftArrowFunctionKey, count - filesPerFolder), (UInt16(124), NSRightArrowFunctionKey, count)] {
                let characters = String(UnicodeScalar(scalar)!)
                if let event = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [], timestamp: 0, windowNumber: window.windowNumber, context: nil, characters: characters, charactersIgnoringModifiers: characters, isARepeat: false, keyCode: code) { NSApp.postEvent(event, atStart: false) }
                await settle(0.1)
                let deadline = Date().addingTimeInterval(3)
                while explorer.numberOfRows != expected && Date() < deadline { await settle() }
                check(explorer.numberOfRows == expected, "explorer keyboard disclosure failed: \(code) rows \(explorer.numberOfRows), expected \(expected)")
            }
        }
        print("table scroll complete")
        for i in 0..<12 {
            await measure("chat.resize") { window.setContentSize(NSSize(width: i % 2 == 0 ? 1100 : 1400, height: i % 3 == 0 ? 600 : 850)) }
            inspect("resize-\(i)")
            if views(MessageTextView.self).filter({ $0.visibleRect.intersects($0.bounds) }).isEmpty {
                await settle(0.5)
                inspect("resize-stable-\(i)")
            }
            if let target = store.terminal { store.chat.observeQueue(MessageQueue(revision: i, messages: i % 2 == 0 ? [QueuedMessage(id: "queued", text: "Synthetic pending request", status: "pending")] : []), target: target) }
            await settle()
            inspect("queue-\(i)")
            if let term = store.terminal { store.terminalModes[term.id] = true; await settle(); store.terminalModes[term.id] = false; await settle() }
            inspect("mode-\(i)")
        }
        for i in 0..<(quick ? 4 : 10) {
            store.openTerminal("box-a", "thread-\(i % 2)")
            store.chat.close()
            store.chat.history.replace(TranscriptPage(events: (0..<400).map {
                var row = event($0)
                row.id = "thread-\(i % 2)-" + row.id
                return row
            }))
            await settle()
            inspect("thread-\(i)")
        }
        if let target = store.terminal {
            let activeIndex = units.firstIndex(where: { $0.displayName == target.target }) ?? 0
            await mount(ChatPane(term: target, chat: store.chat).environment(store))
            for index in 0..<(quick ? 8 : 20) {
                await measure("status.chat") {
                    units[activeIndex].activity = index % 2 == 0 ? "working" : "idle"
                    store.frames["box-a"] = HostStatus(id: "box-a", units: units)
                }
                inspect("chat-only-status-\(index)")
            }
            listings = try await makeListings()
            await mount(RenderingNavigation(store: store, listings: listings, expanded: Set(folders)))
            for index in 0..<(quick ? 8 : 20) {
                await measure("status.navigation") {
                    units[activeIndex].activity = index % 2 == 0 ? "working" : "idle"
                    store.frames["box-a"] = HostStatus(id: "box-a", units: units)
                }
                inspect("navigation-status-\(index)", chat: false)
            }
            listings = try await makeListings()
            await mount(RenderHost(store: store, listings: listings, expanded: Set(folders)))
        }
        print("REFRESH BASE", views(NSTableView.self).map(\.numberOfRows), listings.children.count)
        listingGate.pause()
        store.apply(.host(id: "box-a", status: HostStatus(id: "box-a", units: []), ts: nil))
        await settle()
        inspect("missing-unit")
        check(views(NSTableView.self).contains { $0.numberOfRows == 101 + filesPerFolder * 100 }, "same-root refresh blanked the explorer: \(views(NSTableView.self).map(\.numberOfRows)), cached directories \(listings.children.count)")
        store.apply(.host(id: "box-a", status: HostStatus(id: "box-a", units: units), ts: nil))
        listingGate.resume()
        await settle()
        for unit in units { runner.sessions[unit.displayName] = unit.session_id }
        listings = try await makeListings()
        await mount(RenderHost(store: store, listings: listings, expanded: Set(folders), lifecycle: true))
        await ready("workspace initial")
        check(store.chat.history.items.count == 400, "workspace did not load mock transcript")
        var remembered: [String: ChatHistory] = [:]
        for index in 0..<(quick ? 4 : 8) {
            if let previous = store.terminal {
                store.chat.history.browse()
                if let scroll = chatScroll() { self.scroll(scroll, delta: 380); await settle(0.1) }
                if let id = store.chat.history.items.first?.id { store.chat.history.toggle(id) }
                check(store.chat.history.scrollAnchor != nil, "scrolling did not record a conversation anchor")
                remembered[previous.id] = store.chat.history
            }
            runner.hold = true
            store.openTerminal("box-a", "thread-\(index % 2)")
            if let target = store.terminal, let cached = remembered[target.id] {
                check(store.chat.history === cached && !store.chat.history.items.isEmpty, "warm switch did not restore target synchronously")
                await settle()
                inspect("warm-switch-pending-\(index)")
                if let anchor = cached.scrollAnchor, let row = cached.items.first(where: { $0.id == anchor }), let firstLine = row.event.text?.components(separatedBy: "\n").first {
                    check(views(MessageTextView.self).contains { $0.visibleRect.intersects($0.bounds) && $0.string.hasPrefix(firstLine) }, "warm switch lost visible anchor")
                }
            }
            if let target = store.terminal { check(store.chat.history.items.allSatisfy { $0.id.hasPrefix(target.target + "-") }, "new target displayed previous thread") }
            runner.release()
            await ready("thread")
            inspect("workspace-thread-\(index)")
            guard let target = store.terminal else { preconditionFailure("missing target") }
            store.terminalModes[target.id] = true
            await settle()
            store.terminalModes[target.id] = false
            await ready("mode")
            check(store.chat.history.items.count == 400, "workspace mode switch lost rows")
            inspect("workspace-mode-\(index)")
            store.chat.close()
            store.chat.ended = true
            await settle()
            inspect("follow-ended-\(index)")
            runner.hold = true
            Task { await store.chat.open(target, store: store) }
            await settle()
            check(!runner.pending.isEmpty && !store.chat.history.items.isEmpty, "reconnect erased cached rows")
            inspect("reconnect-pending-\(index)")
            runner.release()
            await settle(0.1)
            units[index % 2].session_id = "changed-\(index)"
            units[index % 2].model = "synthetic-model-\(index)"
            units[index % 2].effort = "high"
            runner.sessions[target.target] = units[index % 2].session_id
            runner.hold = true
            let cachedSession = store.chat.history
            store.apply(.host(id: "box-a", status: HostStatus(id: "box-a", units: units), ts: nil))
            await settle()
            check(store.chat.history === cachedSession && !store.chat.history.items.isEmpty, "session rebinding blanked cached rows")
            inspect("rebind-pending-\(index)")
            runner.release()
            await ready("session")
            check(store.chat.history.items.count == 400, "session change lost rows")
            inspect("session-change-\(index)")
            store.apply(.host(id: "box-a", status: HostStatus(id: "box-a", units: []), ts: nil))
            await settle()
            check(store.chat.history.items.count == 400, "missing status unit lost transcript")
            inspect("workspace-missing-unit-\(index)")
            store.apply(.host(id: "box-a", status: HostStatus(id: "box-a", units: units), ts: nil))
            await settle()
        }
        store.inventory = [InventoryHost(id: "box-a", local: false)]
        await settle(0.1)
        check(!views(NSTableView.self).contains { $0.numberOfRows == 101 + filesPerFolder * 100 }, "remote explorer displayed local disk")
        store.inventory = [InventoryHost(id: "box-a", local: true)]
        let restoredDeadline = Date().addingTimeInterval(15)
        while (listings.rows.count != 100 + filesPerFolder * 100 || !views(NSTableView.self).contains(where: { $0.numberOfRows == 101 + filesPerFolder * 100 })) && Date() < restoredDeadline { await settle(0.1) }
        check(listings.rows.count == 100 + filesPerFolder * 100, "local explorer did not restore before idle measurement")
        await settle(0.25)
        try await Task.sleep(for: .seconds(2))
        print("IDLE BEGIN", "calls", runner.calls, "rows", store.chat.history.items.count, "loading", store.chat.loading, "failure", store.chat.failure?.error?.code as Any)
        let cpu = LiveMetrics.cpuSeconds(), footprint = LiveMetrics.footprintMB()
        try await Task.sleep(for: .seconds(3))
        print("IDLE END", "calls", runner.calls, "rows", store.chat.history.items.count, "loading", store.chat.loading, "failure", store.chat.failure?.error?.code as Any)
        metrics["idle.cpu_s"] = [LiveMetrics.cpuSeconds() - cpu]
        metrics["idle.footprint_mb"] = [LiveMetrics.footprintMB()]
        metrics["idle.growth_mb"] = [LiveMetrics.footprintMB() - footprint]
        for table in views(NSTableView.self) where table.numberOfRows > 0 {
            if let scroll = table.enclosingScrollView { self.scroll(scroll, delta: -Int32(min(table.bounds.height, CGFloat(Int32.max)))) }
            await settle(0.1)
            for _ in 0..<80 where !NSLocationInRange(table.numberOfRows - 1, table.rows(in: table.visibleRect)) {
                if let scroll = table.enclosingScrollView { self.scroll(scroll, delta: -560) }
                await settle(0.1)
            }
            inspect("last-table-row")
            check(NSLocationInRange(table.numberOfRows - 1, table.rows(in: table.visibleRect)), "last table row was not visible: \(table.numberOfRows), \(table.rows(in: table.visibleRect))")
            if let scroll = table.enclosingScrollView { print("TABLE END", table.numberOfRows, table.rows(in: table.visibleRect), scroll.contentView.bounds, scroll.documentView?.frame as Any, table.rect(ofRow: table.numberOfRows - 1)) }
        }
        if var last = store.chat.history.items.last?.event {
            last.kind = "assistant"
            let longText = String(repeating: "A long synthetic paragraph with **bold**, `code`, and text that wraps across several lines. ", count: 150)
                + "\n\n| Column | Value |\n| --- | --- |\n" + String(repeating: "| Synthetic | Long table cell |\n", count: 80)
                + "\n```swift\n" + String(repeating: "let syntheticValue = 42\n", count: 120) + "```"
            for index in 0..<12 {
                last.text = longText + "\n\nRevision \(index)"
                store.chat.history.apply([last])
                await settle()
                inspect("long-stream-\(index)")
                check(views(MessageTextView.self).contains { $0.visibleRect.intersects($0.bounds) && $0.string.hasPrefix("A long synthetic paragraph") }, "long stream was not visible")
            }
            window.setContentSize(NSSize(width: 1100, height: 600))
            await settle()
            inspect("long-stream-resize")
        }
        let summary = metrics.mapValues { values -> [String: Double] in
            let sorted = values.sorted()
            return ["mean": values.reduce(0, +) / Double(values.count), "p95": sorted[min(sorted.count - 1, Int(Double(sorted.count) * 0.95))], "max": sorted.last ?? 0]
        }
        let report: [String: Any] = ["metrics": summary, "failures": failures, "samples": samples, "os": ProcessInfo.processInfo.operatingSystemVersionString]
        let data = try JSONSerialization.data(withJSONObject: report, options: [.prettyPrinted, .sortedKeys])
        try data.write(to: URL(fileURLWithPath: CommandLine.arguments[1]))
        print(String(decoding: data, as: UTF8.self))
        listings.stop()
        store.chat.close()
        window.close()
        if !failures.isEmpty && env["AIRSHIP_RENDER_BASELINE"] != "1" { exit(1) }
    }

    @MainActor static func main() {
        setbuf(stdout, nil)
        NSApplication.shared.setActivationPolicy(.accessory)
        _ = NSEvent.addLocalMonitorForEvents(matching: .scrollWheel) { event in
            if let target = scrollTarget, target.window === window { target.scrollWheel(with: event); return nil }
            return event
        }
        Task { @MainActor in
            do { try await RenderStateHarness.main(); try await run() } catch { print(error); exit(1) }
            exit(0)
        }
        NSApp.run()
    }
}
