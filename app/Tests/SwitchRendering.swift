import AppKit
import SwiftUI
import Synchronization

final class SwitchTrace: Sendable {
    static let values = Mutex<[String: Double]>([:])
    static func mark(_ stage: String) { record(stage, CACurrentMediaTime()) }
    static func record(_ stage: String, _ value: Double) { values.withLock { if $0[stage] == nil { $0[stage] = value } } }
}

private final class SwitchRunner: CLIRunner, Sendable {
    let path: String?
    init(_ path: String) { self.path = path }
    func run(_ args: [String], host: String?, timeout: TimeInterval?) async -> Envelope {
        guard args.first == "transcript", args.count > 1, let position = args.firstIndex(of: "--before"),
              args.indices.contains(position + 1), let end = Int(args[position + 1]) else { return .success() }
        let file = URL(fileURLWithPath: NSHomeDirectory()).appendingPathComponent("switch-pages/" + args[1] + ".json")
        do {
            let envelope = try JSONDecoder().decode(Envelope.self, from: Data(contentsOf: file))
            let events = envelope.data?["events"]?.array ?? []
            let start = max(0, end - 100)
            return .success(.object(["session_id": .string(args[1]), "events": .array(Array(events[start..<end])), "before": start > 0 ? .string(String(start)) : .null]))
        } catch { return .local("internal", error.localizedDescription) }
    }
    func spawnDetached(_ args: [String], host: String?, log: String) -> Envelope { preconditionFailure("unexpected spawn") }
}

@MainActor private struct SwitchHost: View {
    let store: AirshipStore
    @FocusState private var filter: Bool
    var body: some View {
        NavigationSplitView {
            SidebarView(filterFocus: $filter).navigationSplitViewColumnWidth(250)
        } detail: {
            if let term = store.terminal { UnitWorkspace(term: term) }
        }.environment(store)
    }
}

@MainActor private final class SwitchFrames: NSObject {
    let name: String
    let warm: Bool
    var link: CADisplayLink?
    var continuation: CheckedContinuation<Void, Never>?
    var frame = 0
    var painted = false
    var refreshFrames = 0
    var start = 0.0
    var firstPaint = 0.0
    var paintedOffset: CGFloat?
    var paintedRows: [ObjectIdentifier] = []
    init(_ name: String, warm: Bool) { self.name = name; self.warm = warm }
    func run() async {
        let deadline = ContinuousClock.now + .seconds(15)
        let timeout = Task {
            try await Task.sleep(until: deadline, clock: .continuous)
            guard continuation != nil else { return }
            RenderingHarness.check(false, "Timed out waiting for \(warm ? "warm " : "")switch to \(name) after \(frame) frames, painted \(painted), refresh frames \(refreshFrames)")
            finish()
        }
        defer { timeout.cancel() }
        await withCheckedContinuation { continuation in
            self.continuation = continuation
            link = RenderingHarness.window.contentView?.displayLink(target: self, selector: #selector(tick(_:)))
            link?.add(to: .main, forMode: .common)
        }
    }
    private func finish() {
        link?.invalidate()
        link = nil
        continuation?.resume()
        continuation = nil
    }
    @objc func tick(_ link: CADisplayLink) {
        guard continuation != nil else { return }
        let store = RenderingHarness.store!
        if frame == 0 {
            SwitchTrace.values.withLock { $0 = [:] }
            start = CACurrentMediaTime()
            ShellState.shared.activate(RowID.unit(host: "local", name: name).key, store, focusTerminal: false)
            SwitchTrace.mark("activated")
            if warm { RenderingHarness.check(!store.chat.history.items.isEmpty, "warm selection returned empty history") }
        } else {
            RenderingHarness.window.contentView?.layoutSubtreeIfNeeded()
            RenderingHarness.window.displayIfNeeded()
            let visible = RenderingHarness.views(MessageTextView.self).contains {
                !$0.isHiddenOrHasHiddenAncestor && $0.visibleRect.intersects($0.bounds) && $0.string.contains(name + " message") && ($0.layoutManager?.numberOfGlyphs ?? 0) > 0
            }
            if warm { RenderingHarness.check(visible, frame == 1 ? "blank first frame on warm switch" : "blank cached frame while reconciling") }
            if SwitchTrace.values.withLock({ $0["applied"] != nil }) { refreshFrames += 1 }
            if visible && !painted {
                painted = true; firstPaint = CACurrentMediaTime()
                paintedOffset = RenderingHarness.chatScroll()?.contentView.bounds.minY
                paintedRows = store.chat.history.items.map(ObjectIdentifier.init)
                RenderingHarness.metrics["switch.\(warm ? "warm" : name).paint_ms", default: []].append((firstPaint - start) * 1000)
                if !warm {
                    let budget = name == "remote" ? 3.0 : 0.1
                    RenderingHarness.check(firstPaint - start < budget, "\(name) first paint exceeded \(budget) s from activation")
                }
            }
            let refreshed = refreshFrames >= (warm ? 3 : 1)
            if painted && refreshed {
                let stamps = SwitchTrace.values.withLock { $0 }
                if warm {
                    RenderingHarness.check(paintedRows == store.chat.history.items.map(ObjectIdentifier.init), "warm reconciliation replaced cached rows")
                    if let offset = paintedOffset, let scroll = RenderingHarness.chatScroll() {
                        RenderingHarness.check(abs(offset - scroll.contentView.bounds.minY) < 1, "warm reconciliation jumped")
                    }
                } else if name == "remote" {
                    RenderingHarness.check(stamps["placeholder"] != nil, "remote switch had no stable placeholder")
                    RenderingHarness.check(stamps["hint"].map { $0 - start >= 0.15 && $0 - start < 0.3 } == true, "remote loading hint was not delayed 150 ms")
                } else {
                    RenderingHarness.check(stamps["hint"] == nil, "fast load flashed a loading hint")
                }
                let prefix = "switch.\(warm ? "warm" : name)."
                if let ready = stamps["applied"] { RenderingHarness.metrics[prefix + "ready_ms", default: []].append((ready - start) * 1000) }
                if let bytes = stamps["page_bytes"] { RenderingHarness.metrics[prefix + "received_bytes", default: []].append(bytes) }
                for (label, a, b) in [("activation", start, stamps["activated"]), ("task", stamps["activated"] ?? start, stamps["launch"]), ("process", stamps["launch"] ?? start, stamps["process"]), ("bytes", stamps["process"] ?? start, stamps["bytes"]), ("decode", stamps["bytes"] ?? start, stamps["prepare_start"]), ("prepare", stamps["prepare_start"] ?? start, stamps["prepared"]), ("delivery", stamps["prepared"] ?? start, stamps["apply_start"]), ("apply", stamps["apply_start"] ?? start, stamps["applied"]), ("layout", stamps["applied"] ?? start, warm ? nil : firstPaint)] {
                    if let b { RenderingHarness.metrics[prefix + label + "_ms", default: []].append((b - a) * 1000) }
                }
                finish()
            }
        }
        frame += 1
    }
}

extension RenderingHarness {
    @MainActor static func switchFixtures() async throws {
        let previous = store
        previous?.chat.close()
        guard let path = ProcessInfo.processInfo.environment["AIRSHIP_SWITCH_FIXTURE"] else { preconditionFailure("missing fixture") }
        store = AirshipStore(env: ["AIRSHIP_PREVIEW": "1"], runner: SwitchRunner(path), feedsEnabled: false)
        store.inventory = [InventoryHost(id: "local", local: true)]
        let names = ["seed", "cold", "tools", "remote"]
        store.frames["local"] = HostStatus(id: "local", units: names.map { Unit(name: $0, runtime: "synthetic", activity: "idle", session_id: $0) })
        let root = URL(fileURLWithPath: NSHomeDirectory()).appendingPathComponent("switch-pages")
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        for name in names {
            let events: [[String: Any]] = (0..<200).map { index in
                var event: [String: Any] = ["id": name + "-\(index)", "kind": "assistant", "text": name + " message \(index)\n\n" + (self.event(index).text ?? "")]
                if name == "tools" && index % 3 != 2 {
                    event["kind"] = "tool"
                    event["tool"] = ["name": "shell", "title": "Synthetic output \(index)", "status": "ok", "result": ["text": String(repeating: "synthetic output line\n", count: 500), "diff": String(repeating: "+synthetic changed line\n", count: 500)]]
                }
                return event
            }
            var data = try JSONSerialization.data(withJSONObject: ["schema": "airship/v1", "ok": true, "data": ["session_id": name, "events": events]])
            data.append(10)
            try data.write(to: root.appendingPathComponent(name + ".json"))
            metrics["switch." + name + ".page_bytes"] = [Double(data.count)]
            for count in [20, 100, 120] {
                var small = try JSONSerialization.data(withJSONObject: ["schema": "airship/v1", "ok": true, "data": ["session_id": name, "events": Array(events.suffix(count)), "before": String(200 - count)]])
                small.append(10)
                try small.write(to: root.appendingPathComponent(name + "-\(count).json"))
            }
        }
        store.openTerminal("local", "seed")
        await mount(SwitchHost(store: store))
        for name in ["cold", "tools", "cold", "remote"] {
            let warm = name == "cold" && store.chat.history.session == "tools"
            if warm { try Data().write(to: root.appendingPathComponent(name + "-delay")) }
            await SwitchFrames(name, warm: warm).run()
            await settle(0.2)
            if name == "cold", store.chat.history.items.count == 20, let target = store.terminal {
                let last = store.chat.history.items.last
                await store.chat.earlier(target, store: store)
                check(store.chat.history.items.count == 120 && store.chat.history.items.last === last && store.chat.history.before == "80", "small initial page lost older history")
                await settle()
            }
        }
        store.chat.close()
        await settle(0.05)
        SwitchTrace.values.withLock { $0 = [:] }
        let received = FixtureEvent()
        var complete = false
        let reader = Transcript(path: path, target: TermTarget(host: "local", target: "tools", title: "Tools"), loadTail: true) { lines in
            for line in lines { if case .page(let page) = line { complete = page.events?.count == 200; received.signal() } }
        }
        reader.start()
        await received.wait("full tool page")
        reader.stop()
        let stamps = SwitchTrace.values.withLock { $0 }
        check(complete, "full 200-event tool page was not delivered")
        if let bytes = stamps["bytes"], let process = stamps["process"] {
            metrics["switch.full200.bytes_ms"] = [(bytes - process) * 1000]
            check(bytes - process < 0.15, "first bytes of the full page must arrive within 150 ms of process launch")
        } else { check(false, "missing full-page byte probe") }
        window.contentView = NSView()
        store = previous
    }
}
