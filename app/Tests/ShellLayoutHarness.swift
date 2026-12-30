import AppKit
import SwiftUI

@main struct ShellLayoutHarness {
    enum Detail: String, CaseIterable { case chat, terminal, newThread }

    @MainActor static func views<T: NSView>(_ type: T.Type, in root: NSView) -> [T] {
        ((root as? T).map { [$0] } ?? []) + root.subviews.flatMap { views(type, in: $0) }
    }

    @MainActor static func settle(_ window: NSWindow, _ seconds: Double = 0.15) async {
        let end = Date().addingTimeInterval(seconds)
        repeat {
            try? await Task.sleep(for: .milliseconds(5))
            window.contentView?.layoutSubtreeIfNeeded()
        } while Date() < end
    }

    @MainActor static func show(_ detail: Detail, store: AirshipStore) {
        store.closeTerminal()
        switch detail {
        case .chat, .terminal:
            ShellState.shared.activate(RowID.unit(host: "box-a", name: "thread-0").key, store, focusTerminal: false)
            if let target = store.terminal { store.terminalModes[target.id] = detail == .terminal }
        case .newThread:
            store.pendingSession = ThreadDraft(LaunchResolver.initial(snapshot: store.launchCatalog.snapshot, local: "box-a", inherit: ("box-a", NSHomeDirectory())))
            ShellState.shared.selection = nil
        }
    }

    @MainActor static func connect(_ failed: Bool, store: AirshipStore) {
        if failed {
            store.feedUp = false
            store.connection = .offline
            store.connectionFailure = .local(
                "service_unavailable", "host service connect failed (connection_refused)",
                hint: "Reconnect with airship service ensure --operator; inspect persistent failures with airship doctor --json"
            )
        } else {
            store.connectionFailure = nil
            store.feedUp = true
            store.connection = .connected
        }
    }

    @MainActor static func sidebarFocus(_ window: NSWindow, in host: NSView, store: AirshipStore) async {
        let shell = ShellState.shared
        let columns = shell.columns, preview = PreviewWindow.window
        defer {
            shell.columns = columns
            PreviewWindow.window = preview
            store.explorerOpen = false
            shell.refreshFocus()
        }
        PreviewWindow.window = window
        store.frames["box-a"]?.units?.append(Unit(name: "following-thread", parent: "thread-0"))
        show(.chat, store: store)
        store.explorerOpen = true
        shell.columns = .detailOnly
        await settle(window, 0.4)
        guard let explorer = views(ExplorerNativeTable.self, in: host).first,
              let right = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [.numericPad, .function],
                                          timestamp: 0, windowNumber: window.windowNumber, context: nil, characters: "\u{F703}",
                                          charactersIgnoringModifiers: "\u{F703}", isARepeat: false, keyCode: 124)
        else { preconditionFailure("The Explorer and arrow event are required for the sidebar focus check") }
        precondition(window.makeFirstResponder(explorer) && window.firstResponder === explorer)
        shell.refreshFocus()
        let parent = SidebarGroup.parent("box-a:thread-0"), shown = shell.shownKey(store)
        precondition(!shell.sidebarFocused && !SidebarTree.handleDisclosure(right, store) && !SidebarTree.isOpen(parent, store))
        ShellActions.perform(.focusList, store)
        let deadline = Date().addingTimeInterval(2)
        while !shell.sidebarFocused && Date() < deadline { await settle(window) }
        precondition(shell.sidebarFocused && !shell.explorerFocused && window.firstResponder !== explorer, "One Focus List action transfers focus from Explorer to the revealed sidebar")
        precondition(SidebarTree.handleDisclosure(right, store) && SidebarTree.isOpen(parent, store), "Right expands the selected parent from the sidebar")
        guard let currentExplorer = views(ExplorerNativeTable.self, in: host).first else { preconditionFailure("Explorer stayed open") }
        precondition(window.makeFirstResponder(currentExplorer))
        shell.refreshFocus()
        precondition(!shell.sidebarFocused && shell.explorerFocused && shell.shownKey(store) == shown, "Moving focus to Explorer clears sidebar focus and preserves selection")
        SidebarTree.setOpen(parent, false, store)
        print("Sidebar focus, disclosure and selection checks passed")
    }

    final class Marker: NSView {}

    struct Probe: NSViewRepresentable {
        let label: String

        func makeNSView(context: Context) -> Marker {
            let view = Marker()
            view.identifier = NSUserInterfaceItemIdentifier(label)
            return view
        }

        func updateNSView(_ view: Marker, context: Context) {}
    }

    @MainActor static func main() async throws {
        _ = NSApplication.shared
        NSApp.setActivationPolicy(.prohibited)
        let store = AirshipStore(env: ["AIRSHIP_MOCK": "1", "AIRSHIP_PREVIEW": "1"], feedsEnabled: false)
        defer { store.shutdown(); ZoomState.shared.set(0) }
        store.inventory = [InventoryHost(id: "box-a", local: true)]
        store.frames["box-a"] = HostStatus(id: "box-a", units: (0..<120).map {
            Unit(name: "thread-\($0)", runtime: "codex", activity: $0 % 9 == 0 ? "working" : "idle", session_id: "synthetic-\($0)", dir: NSHomeDirectory())
        })
        let host = NSHostingView(rootView: RootView().environment(store))
        host.sceneBridgingOptions = [.toolbars, .title]
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 1180, height: 760), styleMask: [.titled, .closable, .miniaturizable, .resizable, .fullSizeContentView], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.toolbarStyle = .unified
        window.contentView = host
        defer { window.contentView = NSView(); window.close() }
        await settle(window, 0.5)

        var failures: [String] = [], samples = 0
        func renderedTerminal(in root: NSView) -> AirshipGhosttyView? {
            guard let target = store.terminal, store.showsTerminal(target),
                  let view = store.terminals.peek(target.id)?.view,
                  view.window === window, view.isDescendant(of: root),
                  !view.isHiddenOrHasHiddenAncestor, !view.bounds.isEmpty else { return nil }
            return view
        }
        func inside(_ view: NSView, _ label: String, _ stage: String) {
            let frame = view.convert(view.bounds, to: host)
            let bounds = host.bounds.insetBy(dx: -1, dy: -1)
            guard frame.minY < bounds.minY || frame.maxY > bounds.maxY else { return }
            failures.append("\(stage): \(label) \(frame.integral) outside window content \(host.bounds.integral)")
        }
        func checkBanner(in pane: NSView, _ stage: String) {
            let markers = views(Marker.self, in: pane)
            let bounds = pane.convert(pane.bounds, to: nil).intersection(window.contentLayoutRect)
            func check(_ label: String, within rect: NSRect) -> NSRect {
                guard let marker = markers.first(where: { $0.identifier?.rawValue == label && !$0.isHiddenOrHasHiddenAncestor }) else {
                    failures.append("\(stage): missing \(label)")
                    return .zero
                }
                let frame = marker.convert(marker.bounds, to: nil)
                if frame.isEmpty || !rect.insetBy(dx: -1, dy: -1).contains(frame) {
                    failures.append("\(stage): \(label) \(frame.integral) outside \(rect.integral)")
                }
                return frame
            }
            let banner = check("connection banner", within: bounds)
            for action in ["Reconnect", "Copy"] {
                _ = check(action, within: banner.intersection(bounds))
            }
        }
        for detail in Detail.allCases {
            for failed in [false, true] {
                for zoom in [0, ZoomState.levels.upperBound] {
                    ZoomState.shared.set(zoom)
                    show(detail, store: store)
                    connect(failed, store: store)
                    let deadline = Date().addingTimeInterval(3)
                    func shown() -> Bool {
                        if detail == .terminal { return renderedTerminal(in: host) != nil }
                        return (detail == .newThread) == (store.terminal == nil) && !views(PromptTextView.self, in: host).isEmpty
                    }
                    while !shown() && Date() < deadline {
                        if (detail == .newThread) != (store.terminal == nil) { show(detail, store: store) }
                        await settle(window)
                    }
                    await settle(window)
                    guard shown() else {
                        failures.append("\(detail.rawValue): detail state did not open")
                        continue
                    }
                    if detail == .chat {
                        precondition(renderedTerminal(in: host) == nil, "Chat selection cannot satisfy terminal readiness")
                    }
                    let minimum = window.contentMinSize
                    for size in [NSSize(width: 1180, height: 760), minimum, NSSize(width: 900, height: 600), NSSize(width: 1600, height: 1000)] {
                        window.setContentSize(size)
                        await settle(window)
                        let stage = "\(detail.rawValue) \(failed ? "connection failure" : "connected") zoom \(ZoomState.shared.percentage) \(Int(host.bounds.width))x\(Int(host.bounds.height))"
                        samples += 1
                        let splits = views(NSSplitView.self, in: host)
                        for split in splits { inside(split, "split view", stage) }
                        guard let split = splits.first(where: { split in
                            guard let sidebar = split.arrangedSubviews.first else { return false }
                            return views(NSSplitView.self, in: sidebar).isEmpty && !views(NSTableView.self, in: sidebar).isEmpty
                        }) else { failures.append(stage + ": missing navigation split view with a sidebar list"); continue }
                        guard split.arrangedSubviews.count >= 2 else { failures.append(stage + ": missing columns"); continue }
                        inside(split.arrangedSubviews[0], "sidebar column", stage)
                        inside(split.arrangedSubviews[1], "detail column", stage)
                        if failed { checkBanner(in: split.arrangedSubviews[1], stage) }
                        if let sidebar = views(NSTableView.self, in: split.arrangedSubviews[0]).first?.enclosingScrollView { inside(sidebar, "sidebar list", stage) }
                        else { failures.append(stage + ": missing sidebar list") }
                        if detail == .terminal {
                            guard let terminal = renderedTerminal(in: split.arrangedSubviews[1]) else {
                                failures.append(stage + ": missing rendered terminal in detail column")
                                continue
                            }
                            inside(terminal, "terminal", stage)
                        } else {
                            if let prompt = views(PromptTextView.self, in: split.arrangedSubviews[1]).first { inside(prompt.enclosingScrollView ?? prompt, "composer", stage) }
                            else { failures.append(stage + ": missing composer") }
                        }
                    }
                }
            }
        }
        connect(false, store: store)
        ZoomState.shared.set(0)
        window.setContentSize(NSSize(width: 1180, height: 760))
        await sidebarFocus(window, in: host, store: store)
        let busyUnits = store.frames["box-a"]?.units
        for size in [NSSize(width: 1180, height: 760), window.contentMinSize] {
            window.setContentSize(size)
            show(.newThread, store: store)
            await settle(window, 0.4)
            guard let draft = store.pendingSession else { failures.append("composer position: missing draft"); continue }
            func position() -> CGFloat? {
                views(PromptTextView.self, in: host).first.map { editor in
                    let view = editor.enclosingScrollView ?? editor
                    return view.convert(view.bounds, to: nil).maxY
                }
            }
            guard let start = position() else { failures.append("composer position: missing composer"); continue }
            let changes: [(String, @MainActor () -> Void)] = [
                ("no suggestions", { store.frames["box-a"]?.units = [] }),
                ("suggestions", { store.frames["box-a"]?.units = busyUnits }),
                ("typed lines", { draft.text = "one\ntwo\nthree\nfour\nfive\nsix" }),
                ("failure", { draft.failure = .local("no_capacity", "No capacity", hint: "Choose another machine") }),
                ("starting", { draft.failure = nil; draft.busy = true }),
            ]
            for (label, change) in changes {
                change()
                await settle(window, 0.3)
                if let now = position(), abs(now - start) <= 1 { continue }
                failures.append("composer position \(Int(size.width))x\(Int(size.height)): moved from \(start) to \(position() ?? -1) on \(label)")
            }
            draft.busy = false; draft.text = ""
        }
        for failure in failures { print("FAIL: " + failure) }
        fflush(stdout)
        precondition(failures.isEmpty, "\(failures.count) shell layout failures across \(samples) window sizes")
        print("Shell layout checks passed: \(samples) window sizes across chat, terminal and new-thread details, connection failure and zoom up to \(Int(ZoomState.scale(for: ZoomState.levels.upperBound) * 100))%")
    }
}
