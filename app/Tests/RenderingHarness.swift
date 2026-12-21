import AppKit
import SwiftUI
import Darwin
import Synchronization
import ObjectiveC

@MainActor struct RenderHost: View {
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
    @MainActor static var deliveredWheelDelta: CGFloat = 0
    @MainActor static var window: NSWindow!
    @MainActor static var store: AirshipStore!

    @MainActor static func check(_ value: Bool, _ message: String) {
        if !value && !failures.contains(message) { failures.append(message); print("FAIL: " + message) }
    }

    @MainActor static func views<T: NSView>(_ type: T.Type, in root: NSView? = nil) -> [T] {
        guard let root = root ?? window.contentView else { return [] }
        return ((root as? T).map { [$0] } ?? []) + root.subviews.flatMap { views(type, in: $0) }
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

    @MainActor static func scroll(_ view: NSScrollView, delta: Int32, phase: Int64 = 0, momentum: Int64 = 0) {
        scrollTarget = view
        let center = view.convert(NSPoint(x: view.bounds.midX, y: view.bounds.midY), to: nil)
        if let event = CGEvent(scrollWheelEvent2Source: nil, units: .pixel, wheelCount: 1, wheel1: delta, wheel2: 0, wheel3: 0) {
            event.timestamp = UInt64(ProcessInfo.processInfo.systemUptime * 1_000_000_000)
            event.setIntegerValueField(.scrollWheelEventIsContinuous, value: 1)
            event.setIntegerValueField(.scrollWheelEventScrollPhase, value: phase)
            event.setIntegerValueField(.scrollWheelEventMomentumPhase, value: momentum)
            event.setIntegerValueField(.eventTargetUnixProcessID, value: Int64(getpid()))
            event.setIntegerValueField(.mouseEventWindowUnderMousePointer, value: Int64(window.windowNumber))
            event.setIntegerValueField(.mouseEventWindowUnderMousePointerThatCanHandleThisEvent, value: Int64(window.windowNumber))
            let point = window.convertPoint(toScreen: center)
            event.location = CGPoint(x: point.x, y: (NSScreen.main?.frame.height ?? 0) - point.y)
            if let native = NSEvent(cgEvent: event) {
                check(phase == 0 || !native.phase.isEmpty, "wheel phase lost")
                check(momentum == 0 || !native.momentumPhase.isEmpty, "wheel momentum lost")
                NSApp.postEvent(native, atStart: false)
            }
        }
    }

    @MainActor static func bounceFixtures() async throws {
        let home = NSHomeDirectory()
        let root = home + "/bounce"
        let target = store.terminal?.target ?? "thread-0"
        store.chat.close()
        store.frames["box-a"] = HostStatus(id: "box-a", units: [Unit(name: target, runtime: "codex", activity: "idle", session_id: "synthetic-0", dir: home)])
        for count in [12, 500] {
            try? FileManager.default.removeItem(atPath: root)
            var folders = [root]
            for _ in 0..<8 { folders.append(folders.last! + "/nested") }
            try FileManager.default.createDirectory(atPath: folders.last!, withIntermediateDirectories: true)
            for index in 0..<(count - folders.count) {
                let directory = folders[index % folders.count]
                try Data().write(to: URL(fileURLWithPath: directory + "/file-\(index).swift"))
            }
            let model = ExplorerListings(watchFiles: true) { path, hidden, cwd in
                path == home ? [FileEntry(name: "bounce", path: root, isDir: true)] : FileEntry.list(path, hidden: hidden, keep: cwd)
            }
            model.configure(.init(root: home, hidden: false, cwd: home), directories: [home] + folders)
            let deadline = Date().addingTimeInterval(5)
            while model.rows.count != count && Date() < deadline { await settle() }
            window.setContentSize(NSSize(width: 300, height: 240))
            await mount(ExplorerPane(listings: model, expanded: Set(folders)).environment(store))
            guard let table = views(NSTableView.self).first, let scroll = table.enclosingScrollView else { preconditionFailure("missing explorer") }
            check(table.numberOfRows == count + 1, "bounce fixture row count")
            check(table.rect(ofRow: 0).height >= 28, "explorer options header clips controls")
            print("BOUNCE SCROLL", count, scroll.verticalScrollElasticity.rawValue, scroll.wantsLayer, scroll.contentInsets)
            var ancestor = scroll.superview
            var nested = 0
            while let view = ancestor { if view is NSScrollView { nested += 1 }; ancestor = view.superview }
            check(nested == 0, "explorer has nested scroll ancestors")
            for _ in 0..<100 where !NSLocationInRange(table.numberOfRows - 1, table.rows(in: table.visibleRect)) {
                self.scroll(scroll, delta: -560)
                await settle()
            }
            for mode in ["quiet", "status", "updates", "reveal"] {
                self.scroll(scroll, delta: 160)
                await settle(0.4)
                let name = "bounce.\(count)." + mode
                let probe = BounceFrames(table: table, name: name) { frame in
                    if mode != "quiet" && frame == 12 {
                        self.store.apply(.host(id: "box-a", status: HostStatus(id: "box-a", units: [Unit(name: target, runtime: "codex", activity: mode == "updates" ? "idle" : "working", session_id: "synthetic-0", dir: mode == "reveal" ? folders.last! : home)]), ts: nil))
                        if mode == "updates" { try! Data().write(to: URL(fileURLWithPath: folders.last! + "/arriving.swift")) }
                    }
                }
                await probe.run()
                check(probe.maximumOvershoot > 2, name + " did not rubber-band")
                check(probe.heightChanges == 0, name + " content height changed during gesture/bounce")
                check(probe.insetChanges == 0 && probe.rowHeightChanges == 0, name + " row height/insets changed")
                let maximumStep = scroll.contentView.bounds.height / 2
                check(probe.maximumOffsetStep <= maximumStep && probe.maximumBackwardStep <= maximumStep, name + " scroll position jumped")
                check(probe.maximumAdded <= 8 && probe.maximumRemoved <= 8 && probe.maximumLayouts <= 16, name + " unbounded row churn")
                check(probe.cpu.max() ?? 0 < 16, name + " exceeded 16 ms main-thread frame budget")
                check(probe.dropped <= 2, name + " missed display deadlines")
                let settlementBudget: Double = mode == "reveal" ? 64 : 32
                check(probe.settledCPU.max() ?? 0 <= settlementBudget, name + " stalled after settlement")
                check(probe.returnedToRest, name + " did not settle at bottom")
                await settle(0.3)
                if mode == "updates" { check(model.rows.count == count + 1 && table.numberOfRows == count + 2, name + " lost filesystem update") }
                if mode == "reveal", let index = model.rows.firstIndex(where: { $0.id == folders.last }) {
                    check(NSLocationInRange(index + 1, table.rows(in: table.visibleRect)), name + " lost deferred reveal")
                }
                let visible = table.rows(in: table.visibleRect)
                if visible.location != NSNotFound {
                    for row in max(1, visible.location)..<min(table.numberOfRows, NSMaxRange(visible)) {
                        if let cell = table.view(atColumn: 0, row: row, makeIfNecessary: false) as? NSTableCellView, let label = cell.textField {
                            check(label.stringValue == model.rows[row - 1].entry.name, name + " stale reused cell")
                        }
                    }
                }
                try? FileManager.default.removeItem(atPath: folders.last! + "/arriving.swift")
                await settle(0.2)
            }
            store.frames["box-a"] = HostStatus(id: "box-a", units: [Unit(name: target, runtime: "codex", activity: "idle", session_id: "synthetic-0", dir: home)])
            model.stop()
            await mount(Text("Finished"))
        }
        try FileManager.default.removeItem(atPath: root)
    }

    static func event(_ index: Int, delta: Int = 0) -> TranscriptEvent {
        let paragraph = String(repeating: "Synthetic rendering content with **emphasis**, `code`, and a [link](https://example.com). ", count: index % 5 + 1)
        let text = "Message \(index) revision \(delta)\n\n" + paragraph + (index % 4 == 0 ? "\n\n| Column | Value |\n| --- | --- |\n| Alpha | one |\n| Beta | two |\n\n```swift\n" + String(repeating: "let value = \"synthetic\"\n", count: 12) + "```\n" : "") + String(repeating: " streaming", count: delta % 40)
        return TranscriptEvent(id: "event-\(index)", kind: index % 7 == 0 ? "user" : "assistant", text: text)
    }

    @MainActor static func run() async throws {
        let env = ProcessInfo.processInfo.environment
        precondition(env["AIRSHIP_TEST_NO_SERVICES"] == "1" && env["AIRSHIP_TEST_CONTAINED"] == "1")
        if env["AIRSHIP_RENDER_VIEWER"] == "1" {
            window = NSWindow(contentRect: NSRect(x: 50, y: 50, width: 1000, height: 700), styleMask: [.titled, .closable, .resizable], backing: .buffered, defer: false)
            window.isReleasedWhenClosed = false
            window.makeKeyAndOrderFront(nil)
            try await ViewerRendering.run()
            try finish()
            window.close()
            return
        }
        if env["AIRSHIP_RENDER_SWITCH"] == "1" {
            window = NSWindow(contentRect: NSRect(x: 50, y: 50, width: 1400, height: 850), styleMask: [.titled, .closable, .resizable], backing: .buffered, defer: false)
            window.isReleasedWhenClosed = false
            window.makeKeyAndOrderFront(nil)
            try await switchFixtures()
            try finish()
            window.close()
            return
        }
        let runner = RenderingRunner()
        store = AirshipStore(env: ["AIRSHIP_MOCK": "1", "AIRSHIP_PREVIEW": "1"], runner: runner, feedsEnabled: false)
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
        if env["AIRSHIP_RENDER_BOUNCE"] == "1" {
            listings.stop()
            try await bounceFixtures()
            try finish()
            window.close()
            return
        }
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
            if kind == "explorer", let costs = metrics[kind + ".scroll.main_ms"], !costs.isEmpty {
                check(costs.reduce(0, +) / Double(costs.count) <= 16, "explorer scroll exceeded 16 ms per step")
            }
            table.scrollRowToVisible(table.numberOfRows / 2)
            await settle(0.1)
            let offset = scroll.contentView.bounds.minY
            let firstRow = table.rows(in: table.visibleRect).location
            let insets = scroll.contentInsets
            if kind == "sidebar" {
                check(table.rect(ofRow: 0).height == Space.scaled(28), "sidebar page height")
                check(table.rect(ofRow: firstRow).height == Space.scaled(28), "sidebar unit height")
            }
            units[0].reason = "Synthetic status update while browsing"
            store.frames["box-a"] = HostStatus(id: "box-a", units: units)
            listings.refresh()
            await settle(0.1)
            if kind == "sidebar" {
                check(table.rowHeight == Space.scaled(28) && table.rect(ofRow: firstRow).height == Space.scaled(28), "sidebar height after refresh")
                let updated = scroll.contentInsets
                check(updated.top == insets.top && updated.bottom == insets.bottom && updated.left == insets.left && updated.right == insets.right, "sidebar insets changed on refresh")
            }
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
        listings.stop()
        try await switchFixtures()
        try await bounceFixtures()
        try await ViewerRendering.run()
        try finish()
        listings.stop()
        store.chat.close()
        window.close()
        if !failures.isEmpty && env["AIRSHIP_RENDER_BASELINE"] != "1" { exit(1) }
    }

    @MainActor static func finish() throws {
        let summary = metrics.mapValues { values -> [String: Double] in
            let sorted = values.sorted()
            return ["p50": sorted[sorted.count / 2], "p99": sorted[min(sorted.count - 1, Int(Double(sorted.count) * 0.99))], "mean": values.reduce(0, +) / Double(values.count), "p95": sorted[min(sorted.count - 1, Int(Double(sorted.count) * 0.95))], "max": sorted.last ?? 0]
        }
        let report: [String: Any] = ["metrics": summary, "failures": failures, "samples": samples, "os": ProcessInfo.processInfo.operatingSystemVersionString]
        let data = try JSONSerialization.data(withJSONObject: report, options: [.prettyPrinted, .sortedKeys])
        try data.write(to: URL(fileURLWithPath: CommandLine.arguments[1]))
        print(String(decoding: data, as: UTF8.self))
        if !failures.isEmpty && ProcessInfo.processInfo.environment["AIRSHIP_RENDER_BASELINE"] != "1" { exit(1) }
    }

    @MainActor static func main() {
        setbuf(stdout, nil)
        NSApplication.shared.setActivationPolicy(.accessory)
        BounceRowWork.install()
        _ = NSEvent.addLocalMonitorForEvents(matching: .scrollWheel) { event in
            if let target = scrollTarget, target.window === window {
                deliveredWheelDelta += event.scrollingDeltaY
                target.scrollWheel(with: event)
                return nil
            }
            return event
        }
        Task { @MainActor in
            do { try await RenderStateHarness.main(); try await run() } catch { print(error); exit(1) }
            exit(0)
        }
        NSApp.run()
    }
}

@MainActor private final class BounceFrames: NSObject {
    let table: NSTableView
    let name: String
    let mutation: (Int) -> Void
    var link: CADisplayLink?
    var continuation: CheckedContinuation<Void, Never>?
    var frame = 0
    var previousTime = CACurrentMediaTime()
    var previousCPU = RenderingHarness.threadCPU()
    var previousRows: [ObjectIdentifier: NSRect] = [:]
    var previousHeight: CGFloat = 0
    var previousInsets = NSEdgeInsets()
    var previousRowHeight: CGFloat = 0
    var cpu: [Double] = []
    var dropped = 0
    var droppedAll = 0
    var settledCPU: [Double] = []
    var maximumOvershoot: CGFloat = 0
    var previousOvershoot: CGFloat = 0
    var heightChanges = 0
    var insetChanges = 0
    var rowHeightChanges = 0
    var returnedToRest = false
    var maximumOffsetStep: CGFloat = 0
    var maximumBackwardStep: CGFloat = 0
    var previousOffset: CGFloat = 0
    var previousWheelDelta: CGFloat = 0
    var maximumAdded = 0
    var maximumRemoved = 0
    var maximumLayouts = 0

    init(table: NSTableView, name: String, mutation: @escaping (Int) -> Void) {
        self.table = table; self.name = name; self.mutation = mutation
    }

    func run() async {
        guard let scroll = table.enclosingScrollView else { return }
        BounceRowWork.table = table
        BounceRowWork.layouts = 0
        previousHeight = table.frame.height
        previousRowHeight = table.rowHeight
        previousInsets = scroll.contentInsets
        previousOffset = scroll.contentView.bounds.minY
        previousWheelDelta = RenderingHarness.deliveredWheelDelta
        previousCPU = RenderingHarness.threadCPU()
        previousTime = CACurrentMediaTime()
        await withCheckedContinuation { continuation in
            self.continuation = continuation
            link = table.displayLink(target: self, selector: #selector(tick(_:)))
            link?.add(to: .main, forMode: .common)
        }
    }

    @objc func tick(_ link: CADisplayLink) {
        guard let scroll = table.enclosingScrollView else { return }
        let now = CACurrentMediaTime(), currentCPU = RenderingHarness.threadCPU()
        let elapsed = now - previousTime
        let cost = (currentCPU - previousCPU) * 1000
        let overshoot = max(0, scroll.contentView.bounds.maxY - table.frame.maxY - scroll.contentInsets.bottom)
        let active = frame <= 40 || overshoot > 0.5 || previousOvershoot > 0.5
        if frame > 40 && abs(scroll.contentView.bounds.maxY - table.frame.maxY - scroll.contentInsets.bottom) <= 0.5 { returnedToRest = true }
        previousOvershoot = overshoot
        if cost > 16 { print("BOUNCE SLOW", name, frame, cost, "active", active) }
        if active && abs(scroll.contentView.bounds.minY - previousOffset) > 50 {
            print("BOUNCE OFFSET", name, frame, scroll.contentView.bounds.minY - previousOffset, "wheel", RenderingHarness.deliveredWheelDelta - previousWheelDelta)
        }
        previousWheelDelta = RenderingHarness.deliveredWheelDelta
        if frame > 0 {
            if active {
                cpu.append(cost)
                maximumOffsetStep = max(maximumOffsetStep, abs(scroll.contentView.bounds.minY - previousOffset))
                maximumBackwardStep = max(maximumBackwardStep, previousOffset - scroll.contentView.bounds.minY)
                maximumLayouts = max(maximumLayouts, BounceRowWork.layouts)
            } else { settledCPU.append(cost) }
            RenderingHarness.metrics[name + ".row_layouts", default: []].append(Double(BounceRowWork.layouts))
            BounceRowWork.layouts = 0
            RenderingHarness.metrics[name + ".frame_main_ms", default: []].append(cost)
            RenderingHarness.metrics[name + ".frame_wall_ms", default: []].append(elapsed * 1000)
            let missed = max(0, Int((elapsed / max(0.001, link.duration)).rounded()) - 1)
            droppedAll += missed
            if active { dropped += missed }
        }
        var rows: [ObjectIdentifier: NSRect] = [:]
        table.enumerateAvailableRowViews { row, _ in rows[ObjectIdentifier(row)] = row.frame }
        if frame > 0 {
            RenderingHarness.metrics[name + ".rows_added", default: []].append(Double(rows.keys.filter { previousRows[$0] == nil }.count))
            RenderingHarness.metrics[name + ".rows_removed", default: []].append(Double(previousRows.keys.filter { rows[$0] == nil }.count))
            RenderingHarness.metrics[name + ".rows_reframed", default: []].append(Double(rows.filter { previousRows[$0.key] != nil && previousRows[$0.key] != $0.value }.count))
            if active {
                if table.frame.height != previousHeight { heightChanges += 1 }
                let insets = scroll.contentInsets
                if insets.top != previousInsets.top || insets.bottom != previousInsets.bottom || insets.left != previousInsets.left || insets.right != previousInsets.right { insetChanges += 1 }
                if table.rowHeight != previousRowHeight { rowHeightChanges += 1 }
            }
        }
        if active && frame > 0 {
            maximumAdded = max(maximumAdded, rows.keys.filter { previousRows[$0] == nil }.count)
            maximumRemoved = max(maximumRemoved, previousRows.keys.filter { rows[$0] == nil }.count)
        }
        previousOffset = scroll.contentView.bounds.minY
        previousRows = rows
        previousHeight = table.frame.height
        previousInsets = scroll.contentInsets
        previousRowHeight = table.rowHeight
        maximumOvershoot = max(maximumOvershoot, overshoot)
        RenderingHarness.metrics[name + ".offset", default: []].append(scroll.contentView.bounds.minY)
        RenderingHarness.metrics[name + ".height", default: []].append(table.frame.height)
        if frame == 0 { RenderingHarness.scroll(scroll, delta: -25, phase: 1) }
        if (1..<20).contains(frame) { RenderingHarness.scroll(scroll, delta: -25, phase: 2) }
        if frame == 20 { RenderingHarness.scroll(scroll, delta: 0, phase: 4) }
        if frame == 21 { RenderingHarness.scroll(scroll, delta: -24, momentum: 1) }
        if (22..<40).contains(frame) { RenderingHarness.scroll(scroll, delta: -Int32(40 - frame), momentum: 2) }
        if frame == 40 { RenderingHarness.scroll(scroll, delta: 0, momentum: 3) }
        mutation(frame)
        frame += 1
        previousTime = now; previousCPU = currentCPU
        if frame == 90 {
            link.invalidate(); self.link = nil
            RenderingHarness.metrics[name + ".dropped"] = [Double(dropped)]
            RenderingHarness.metrics[name + ".dropped_including_settlement"] = [Double(droppedAll)]
            RenderingHarness.metrics[name + ".settled_main_ms"] = settledCPU
            RenderingHarness.metrics[name + ".overshoot"] = [maximumOvershoot]
            RenderingHarness.metrics[name + ".height_changes"] = [Double(heightChanges)]
            RenderingHarness.metrics[name + ".active_main_ms"] = cpu
            RenderingHarness.metrics[name + ".offset_step"] = [maximumOffsetStep]
            RenderingHarness.metrics[name + ".backward_step"] = [maximumBackwardStep]
            RenderingHarness.metrics[name + ".active_rows_added"] = [Double(maximumAdded)]
            RenderingHarness.metrics[name + ".active_rows_removed"] = [Double(maximumRemoved)]
            RenderingHarness.metrics[name + ".active_row_layouts"] = [Double(maximumLayouts)]
            RenderingHarness.metrics[name + ".inset_changes"] = [Double(insetChanges)]
            RenderingHarness.metrics[name + ".row_height_changes"] = [Double(rowHeightChanges)]
            BounceRowWork.table = nil
            continuation?.resume(); continuation = nil
        }
    }
}

@MainActor private enum BounceRowWork {
    static weak var table: NSTableView?
    static var layouts = 0

    static func install() {
        let originalSelector = #selector(NSView.layout)
        let replacementSelector = #selector(NSTableRowView.bounceLayout)
        guard let inherited = class_getInstanceMethod(NSTableRowView.self, originalSelector),
              let replacement = class_getInstanceMethod(NSTableRowView.self, replacementSelector) else { preconditionFailure("missing row layout method") }
        class_addMethod(NSTableRowView.self, originalSelector, method_getImplementation(inherited), method_getTypeEncoding(inherited))
        guard let original = class_getInstanceMethod(NSTableRowView.self, originalSelector) else { preconditionFailure("missing row layout method") }
        method_exchangeImplementations(original, replacement)
    }
}

extension NSTableRowView {
    @objc dynamic fileprivate func bounceLayout() {
        if enclosingScrollView?.documentView === BounceRowWork.table { BounceRowWork.layouts += 1 }
        bounceLayout()
    }
}
