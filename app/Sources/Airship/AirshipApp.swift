import SwiftUI
import AppKit
import Network

@main enum Launcher {
    @MainActor static func main() {
        if CommandLine.arguments.contains(TmuxHost.flag) { TmuxHost.runServer() }
        Appearance.applyStored()
        AppIconManager.applyStored()
        AirshipApp.main()
    }
}

struct AirshipApp: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) var delegate
    @State private var store = AirshipStore()
    var body: some Scene {
        WindowGroup("Airship") {
            RootView().environment(store).frame(minWidth: 360, minHeight: 480)
                .task { delegate.store = store; await store.launch(); delegate.install(); PreviewWindow.showIfRequested(store: store) }
        }
        .windowStyle(.hiddenTitleBar)
        .defaultSize(width: 1100, height: 760)
        .commands { ShellMenus(store: store) }
    }
}

// MARK: Menu bar (system.md §6.11), generated from `Shortcuts.all`

/// Every menu item reads its title, key and enabled state from the shortcut table, so menus, tooltips, the
/// palette and the ⌘/ sheet cannot disagree.
struct ShellMenus: Commands {
    let store: AirshipStore
    var body: some Commands {
        appAndFile
        edit
        unitAndHost
        needsYouAndGo
        viewAndHelp
    }

    @CommandsBuilder private var appAndFile: some Commands {
        CommandGroup(replacing: .appSettings) { item(.settings) }
        CommandGroup(replacing: .newItem) {
            item(.new)
            item(.newAgent)
            item(.newOrchestrator)
            item(.newLane)
            Divider()
            item(.addHost)
        }
        CommandGroup(replacing: .saveItem) {
            item(.close)
            item(.closeWindow)
        }
    }

    @CommandsBuilder private var edit: some Commands {
        // One Edit › Undo: a focused field keeps its own undo; otherwise the last permission change (30 s, §8.2).
        CommandGroup(replacing: .undoRedo) {
            let st = ShellState.shared
            let permission = st.undoLive && !st.fieldFocused
            Button(permission ? Shortcuts.find(.undoPermission).title : "Undo") {
                if ShellState.shared.undoLive && !ShellState.shared.fieldFocused { ShellActions.perform(.undoPermission, store) }
                else { NSApp.sendAction(Selector(("undo:")), to: nil, from: nil) }
            }.keyboardShortcut("z", modifiers: .command)
            Button("Redo") { NSApp.sendAction(Selector(("redo:")), to: nil, from: nil) }.keyboardShortcut("z", modifiers: [.shift, .command])
        }
        CommandGroup(after: .pasteboard) {
            Divider()
            item(.copyCommand)
        }
    }

    @CommandsBuilder private var unitAndHost: some Commands {
        CommandMenu("Unit") {
            item(.openTerminal)
            item(.sendMessage)
            item(.details)
            item(.modelContext)
            item(.refreshContext)
            item(.autoNudges)
            item(.restart)
            item(.rename)
            item(.move)
            Menu("Move To") {
                let current = ShellActions.currentUnit(store)
                ForEach(store.hosts.filter { $0 != current?.0 }, id: \.self) { h in
                    Button(store.label(h)) {
                        if let (host, u) = current { store.sheet = .move(PendingMove(source: MoveSource(host: host, name: u.displayName), to: h)) }
                    }
                }
            }.disabled(!ShellActions.enabled(.move, store))
            item(.copyName)
            Divider()
            item(.stop)
            item(.closeToHistory)
        }
        CommandMenu("Host") {
            item(.permissions)
            item(.hostModels)
            item(.doctor)
            item(.reap)
            Divider()
            item(.evacuate)
            item(.removeHost)
        }
    }

    @CommandsBuilder private var needsYouAndGo: some Commands {
        CommandMenu("Needs You") {
            item(.accept)
            item(.acceptAll)
            Divider()
            item(.nextDecision)
            item(.previousDecision)
        }
        CommandMenu("Go") {
            item(.palette)
            item(.filter)
            Divider()
            item(.focusList)
            item(.focusTerminal)
            Divider()
            item(.nextUnit)
            item(.previousUnit)
            let units = ShellActions.visualUnits(store).prefix(9)
            if !units.isEmpty {
                Divider()
                ForEach(Array(units.enumerated()), id: \.offset) { i, pair in
                    Button(pair.1.displayName) { ShellActions.perform(.unitN, store, n: i + 1) }
                        .keyboardShortcut(KeyEquivalent(Character("\(i + 1)")), modifiers: .command)
                }
            }
            if store.hosts.count > 1 {
                Divider()
                ForEach(Array(store.hosts.prefix(7).enumerated()), id: \.offset) { i, h in
                    Button(store.label(h)) { ShellActions.perform(.hostN, store, n: i + 1) }
                        .keyboardShortcut(KeyEquivalent(Character("\(i + 1)")), modifiers: [.option, .command])
                }
            }
        }
    }

    @CommandsBuilder private var viewAndHelp: some Commands {
        CommandGroup(before: .toolbar) {
            Menu("Appearance") {
                // ⌃⌘1–3 (the `appearance` digit range), expanded here the way Go expands ⌘1–9.
                ForEach(Array(Appearance.allCases.enumerated()), id: \.element) { i, a in
                    Button(a.label) { ShellActions.perform(.appearance, store, n: i + 1) }
                        .keyboardShortcut(KeyEquivalent(Character("\(i + 1)")), modifiers: Shortcuts.find(.appearance).chord?.mods.event ?? [.control, .command])
                }
            }
            item(.toggleTerminal, title: store.terminal == nil ? "Show Terminal" : "Hide Terminal")
            item(.toggleExplorer, title: store.explorerOpen ? "Hide Explorer" : "Show Explorer")
            item(.reconnect)
            Divider()
            item(.fontBigger)
            item(.fontSmaller)
            item(.fontReset)
            Divider()
        }
        CommandGroup(replacing: .help) {
            item(.shortcuts)
            item(.tour)
            Button("Airship Help") { NSWorkspace.shared.open(URL(string: "https://airship.party/docs")!) }
        }
    }

    @ViewBuilder private func item(_ id: ShortcutID, title: String? = nil) -> some View {
        let sc = Shortcuts.find(id)
        let button = Button(title ?? sc.title) { ShellActions.perform(id, store) }.disabled(!ShellActions.enabled(id, store))
        if sc.bindsInMenu, let chord = sc.menuEquivalent, let key = chord.keyEquivalent {
            button.keyboardShortcut(key, modifiers: chord.mods.event)
        } else {
            button
        }
    }
}

// MARK: App delegate

@MainActor final class AppDelegate: NSObject, NSApplicationDelegate {
    var store: AirshipStore?
    private var router: KeyRouter?
    private var observers: [NSObjectProtocol] = []
    private var networkDrops: [Date] = []
    private var network: NWPathMonitor?
    private var networkWasUp = true
    private var healthTimer: Timer?
    func install() {
        guard router == nil, let store else { return }
        router = KeyRouter(store: store)
        if ProcessInfo.processInfo.environment["AIRSHIP_DUMP_MENU"] == "1" { DispatchQueue.main.asyncAfter(deadline: .now() + 0.5) { ShellMenuDump.printAndExit() } }
        let c = NSWorkspace.shared.notificationCenter
        observers.append(c.addObserver(forName: NSWorkspace.didWakeNotification, object: nil, queue: .main) { _ in MainActor.assumeIsolated { store.wake() } })
        observers.append(c.addObserver(forName: NSWorkspace.willSleepNotification, object: nil, queue: .main) { _ in MainActor.assumeIsolated { PowerWatch.offer("This Mac is going to sleep", store: store) } })
        observers.append(c.addObserver(forName: NSWorkspace.screensDidSleepNotification, object: nil, queue: .main) { _ in MainActor.assumeIsolated { store.visibility(false); if PowerWatch.powerState().onBattery { PowerWatch.offer("Display sleeping on battery", store: store) } } })
        observers.append(c.addObserver(forName: NSWorkspace.screensDidWakeNotification, object: nil, queue: .main) { _ in MainActor.assumeIsolated { store.visibility(true) } })
        for (name, visible) in [(NSApplication.didHideNotification, false), (NSApplication.didUnhideNotification, true), (NSWindow.didMiniaturizeNotification, false), (NSWindow.didDeminiaturizeNotification, true)] {
            observers.append(NotificationCenter.default.addObserver(forName: name, object: nil, queue: .main) { _ in MainActor.assumeIsolated { store.visibility(visible) } })
        }
        let dc = DistributedNotificationCenter.default()
        observers.append(dc.addObserver(forName: Notification.Name("com.apple.screenIsLocked"), object: nil, queue: .main) { _ in MainActor.assumeIsolated { store.visibility(false, locked: true) } })
        observers.append(dc.addObserver(forName: Notification.Name("com.apple.screenIsUnlocked"), object: nil, queue: .main) { _ in MainActor.assumeIsolated { store.visibility(NSApp.windows.contains { $0.isVisible }) } })
        let monitor = NWPathMonitor()
        monitor.pathUpdateHandler = { [weak self] path in
            Task { @MainActor in
                guard let self else { return }
                let up = path.status == .satisfied
                if self.networkWasUp && !up {
                    let now = Date(); self.networkDrops = self.networkDrops.filter { now.timeIntervalSince($0) < 600 }; self.networkDrops.append(now)
                    if EvacuateOfferPolicy.network(self.networkDrops, now: now) { PowerWatch.offer("Network dropped three times", store: store) }
                }
                self.networkWasUp = up
            }
        }
        monitor.start(queue: DispatchQueue(label: "airship.network")); network = monitor
        healthTimer = Timer.scheduledTimer(withTimeInterval: 5, repeats: true) { _ in
            MainActor.assumeIsolated {
                if EvacuateOfferPolicy.battery(PowerWatch.powerState()) { PowerWatch.offer("Battery at 15% or less", store: store) }
                store.updateHealth()
            }
        }
    }
    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { false }
    /// A ⌘Q that reached Quit anyway (a view took it as a key equivalent) still has to be held (system.md §3.19).
    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        HoldToQuit.shared.shouldTerminate(NSApp.currentEvent) ? .terminateNow : .terminateCancel
    }
    /// Clicking the Dock icon with the window closed brings it back.
    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows: Bool) -> Bool {
        if !hasVisibleWindows, let w = ShellState.shared.mainWindow ?? NSApp.windows.first(where: { $0.canBecomeMain }) { w.makeKeyAndOrderFront(nil) }
        return true
    }
    func applicationWillTerminate(_ notification: Notification) { store?.shutdown(); router?.stop(); network?.cancel(); healthTimer?.invalidate() }
}

/// `AIRSHIP_DUMP_MENU=1`: print the menu bar as "Menu › Item<TAB>keys" and exit, for the conflict audit.
@MainActor enum ShellMenuDump {
    static func printAndExit() {
        func keys(_ item: NSMenuItem) -> String {
            let m = item.keyEquivalentModifierMask
            let mods = (m.contains(.control) ? "⌃" : "") + (m.contains(.option) ? "⌥" : "") + (m.contains(.shift) ? "⇧" : "") + (m.contains(.command) ? "⌘" : "")
            let names: [String: String] = ["\r": "⏎", "\u{8}": "⌫", "\u{7f}": "⌫", "\u{1b}": "⎋", "\u{F700}": "↑", "\u{F701}": "↓", "\u{F702}": "←", "\u{F703}": "→", " ": "␣", "\t": "⇥"]
            let k = item.keyEquivalent
            return k.isEmpty ? "" : mods + (names[k] ?? k.uppercased())
        }
        var seen: [String: String] = [:], duplicates: [String] = []
        func walk(_ menu: NSMenu, _ path: String) {
            for item in menu.items where !item.isSeparatorItem {
                let title = path.isEmpty ? item.title : path + " › " + item.title
                if let sub = item.submenu { walk(sub, title); continue }
                let k = keys(item)
                print("\(title)\t\(k)\t\(item.isEnabled ? "" : "disabled")")
                if !k.isEmpty { if let other = seen[k] { duplicates.append("\(k): \(other) and \(title)") } else { seen[k] = title } }
            }
        }
        if let main = NSApp.mainMenu { walk(main, "") }
        for d in duplicates { print("DUPLICATE\t\(d)") }
        exit(duplicates.isEmpty ? 0 : 1)
    }
}

// MARK: Root layout (system.md §5)

struct RootView: View {
    @Environment(AirshipStore.self) var store
    @AppStorage("sidebarWidth") private var storedSidebarWidth = 360.0
    @State private var resizeStart: Double?
    /// Previews ignore the persisted width (UserDefaults are not isolated by `HOME`) unless the harness sets one.
    private var sidebarWidth: Double {
        get {
            let env = ProcessInfo.processInfo.environment
            if env["AIRSHIP_PREVIEW"] == "1" { return env["AIRSHIP_SIDEBAR_WIDTH"].flatMap(Double.init) ?? 360 }
            return storedSidebarWidth
        }
        nonmutating set { storedSidebarWidth = newValue }
    }
    @State private var shell = ShellState.shared
    @State private var windowWidth: CGFloat?

    private static let sidebarRange: ClosedRange<Double> = 300...560
    private static let overlayBelow: CGFloat = 820

    var body: some View {
        @Bindable var store = store
        GeometryReader { geo in
            let split = geo.size.width >= Self.overlayBelow
            let sidebarW = sidebarColumn(geo.size.width)
            let explorer = explorerShown(geo.size.width)
            HStack(spacing: 0) {
                if !split {
                    if let terminal = store.terminal {
                        if shell.listOverTerminal { PanelView().frame(maxWidth: .infinity) }
                        else { TerminalPane(term: terminal, showsListButton: true) }
                    } else {
                        PanelView().frame(maxWidth: .infinity)
                    }
                } else {
                    if sidebarW > 0 {
                        PanelView().frame(width: sidebarW)
                        divider
                    }
                    if let terminal = store.terminal {
                        if explorer { ExplorerPane().transition(ExplorerDrawer.transition) }
                        TerminalPane(term: terminal).frame(maxWidth: .infinity)
                    } else {
                        HomePane().frame(maxWidth: .infinity)
                    }
                }
            }
            .environment(\.panelLayout, split ? .sidebar : .list)
            .frame(width: geo.size.width, height: geo.size.height)
            .animation(Motion.panel, value: store.explorerOpen)
            .onGeometryChange(for: CGFloat.self) { $0.size.width } action: { windowWidth = $0 }
        }
        .background(P.canvas)
        .background(ShellWindowAccessor())
        .overlay { if store.paletteOpen { paletteStage } }
        .overlay(alignment: .bottom) { toast }
        .sheet(item: Binding(get: { store.settingsOpen ? nil : store.sheet }, set: { store.sheet = $0 })) { sheet in appSheetView(sheet, store: store).environment(store) }
        // Sheets clamp to the window they are attached to (§3.12).
        .environment(\.sheetPresenterWidth, windowWidth)
        .onChange(of: store.terminal) { _, term in
            if let term { shell.lastTerminal = term; shell.listOverTerminal = false; ShellWindowSizer.terminalOpened() }
            else { ShellWindowSizer.terminalClosed() }
        }
        .onChange(of: store.settingsOpen) { _, open in ShellSettingsWindow.shared.set(open: open, store: store) }
        .onReceive(NotificationCenter.default.publisher(for: .airshipFocusList)) { _ in
            if let w = shell.mainWindow { w.makeFirstResponder(w.contentView) }
        }
    }

    /// The Explorer sits between the divider and the terminal; it shows only while the terminal keeps its 516.
    private func explorerShown(_ width: CGFloat) -> Bool {
        guard store.terminal != nil, store.explorerOpen, width >= Self.overlayBelow else { return false }
        let sidebar: Double = shell.sidebarHidden ? 0 : 300 + 1
        return Double(width) >= sidebar + Double(ExplorerPane.width) + 1 + 516
    }

    /// The sidebar's width in the split shell (0 when hidden or below the split): it keeps its width until the
    /// terminal would drop below 516, then yields down to 300.
    private func sidebarColumn(_ width: CGFloat) -> CGFloat {
        guard width >= Self.overlayBelow, !shell.sidebarHidden else { return 0 }
        guard store.terminal != nil else { return CGFloat(min(sidebarWidth, Self.sidebarRange.upperBound)) }
        let room = Double(width) - 517 - (explorerShown(width) ? Double(ExplorerPane.width) + 1 : 0)
        return CGFloat(min(sidebarWidth, max(Self.sidebarRange.lowerBound, room)))
    }

    /// 1px hairline with an 8 pt grab zone; double-click resets the sidebar to 360 (§5.1).
    private var divider: some View {
        Hairline(axis: .vertical).overlay {
            Rectangle().fill(.clear).frame(width: 8).contentShape(Rectangle())
                .onHover { inside in if inside { NSCursor.resizeLeftRight.push() } else { NSCursor.pop() } }
                .onTapGesture(count: 2) { withAnimation(Motion.panel) { sidebarWidth = 360 } }
                .gesture(DragGesture(minimumDistance: 1).onChanged { value in
                    if resizeStart == nil { resizeStart = sidebarWidth }
                    sidebarWidth = min(Self.sidebarRange.upperBound, max(Self.sidebarRange.lowerBound, (resizeStart ?? sidebarWidth) + value.translation.width))
                }.onEnded { _ in resizeStart = nil })
        }
    }

    /// The ⌘K palette over a scrim; clicking the scrim closes it (§3.18).
    private var paletteStage: some View {
        // The palette draws its own scrim and sizes its card to min(560, width - 32); it gets the whole window,
        // with no horizontal padding, so the scrim runs edge to edge.
        CommandPaletteView().padding(.top, 48).frame(maxWidth: .infinity, maxHeight: .infinity).transition(Motion.enter)
    }

    /// Bottom-centre of the content pane (split) or the list (list mode), 480 wide at most (§3.14).
    @ViewBuilder private var toast: some View {
        if let t = store.toast {
            let split = (windowWidth ?? 0) >= Self.overlayBelow
            let lead = split ? sidebarColumn(windowWidth ?? 0) + (shell.sidebarHidden ? 0 : 1) : 0
            // Errors `bad`; an armed two-step confirm `warn`; everything else is a success in `ok` (§3.14).
            AToast(tone: t.error ? .bad : ShellState.shared.armed != nil ? .warn : .ok, message: t.message, hint: t.hint, command: t.command,
                   actions: t.retry.map { [AToastAction(t.retryLabel, key: t.retryLabel == "Undo" ? Shortcuts.key(.undoPermission) : nil, action: $0)] } ?? [],
                   onClose: { store.toast = nil; ShellState.shared.armed = nil })
                .frame(maxWidth: 480)
                .padding(.horizontal, Space.gutter).padding(.bottom, split ? Space.x16 : Space.footerH + Space.x12)
                .frame(maxWidth: .infinity)
                .padding(.leading, lead)
        }
    }

}

/// The sheet a `store.sheet` value presents; shared by the main window and the Settings window.
@MainActor @ViewBuilder func appSheetView(_ sheet: AppSheet, store: AirshipStore) -> some View {
    switch sheet {
    case .removeHost(let h): RemoveHostSheet(host: store.inventory.first { $0.id == h } ?? InventoryHost(id: h))
    case .permissions(let h): PermissionsSheet(host: h, mode: store.permissions(h)?.mode)
    case .permissionUndo(let h, let mode): PermissionsSheet(host: h, mode: mode, currentMode: store.permissions(h)?.mode)
    case .models(let h, let u): ModelPickers(host: h, unit: u)
    case .new(let kind): NewUnitView(kind: kind).onAppear { UserDefaults.standard.set(kind, forKey: "newKind") }
    case .addHost: AddHostSheet()
    case .move(let pending): MoveSheet(pending: pending)
    case .evacuate(let h): EvacuateSheet(host: h)
    case .details(let id): MoveDetailView(id: id)
    case .checks(let checks): ChecksSheet(checks: checks)
    case .shortcuts: ShortcutsSheet()
    case .send(let h, let u): UnitTextSheet(host: h, unit: u, rename: false)
    case .rename(let h, let u): UnitTextSheet(host: h, unit: u, rename: true)
    case .adopt(let h, let p): AdoptSheet(host: h, pane: p)
    }
}

/// Doctor / framework results (§6.8 "Checks"): the check list in a `standard` sheet with Copy report and Done.
struct ChecksSheet: View {
    @Environment(AirshipStore.self) var store
    let checks: [Check]
    var body: some View {
        ASheet("Doctor", subtitle: summary, width: .standard, onCancel: { store.sheet = nil }) {
            CheckList(checks: checks)
        } footer: {
            AButton("Copy report", kind: .quiet, size: .md, key: Shortcuts.key(.sheetCopyReport), help: "Copy every check as text") { copyText(report) }
                .chord(Shortcuts.key(.sheetCopyReport))
            Spacer(minLength: 0)
            AButton("Done", kind: .primary, key: "⎋") { store.sheet = nil }
        }
    }
    private var summary: String {
        let fails = checks.filter { $0.grade == "fail" }.count, warns = checks.filter { ["warn", "wait"].contains($0.grade) }.count
        if fails == 0 && warns == 0 { return "All \(checks.count) \(checks.count == 1 ? "check" : "checks") passed" }
        return [fails > 0 ? "\(fails) failed" : nil, warns > 0 ? "\(warns) \(warns == 1 ? "warning" : "warnings")" : nil].compactMap { $0 }.joined(separator: " · ")
    }
    private var report: String {
        checks.map { c in ([c.grade.uppercased(), c.heading, c.detail, c.remedy].compactMap { $0 }.filter { !$0.isEmpty }).joined(separator: "  ") }.joined(separator: "\n")
    }
}

// MARK: Windows

/// Finds the hosting window for the sizer, the router and full-screen support.
struct ShellWindowAccessor: NSViewRepresentable {
    func makeNSView(context: Context) -> NSView {
        let v = NSView()
        DispatchQueue.main.async {
            guard let w = v.window else { return }
            w.collectionBehavior.insert(.fullScreenPrimary)
            w.minSize = NSSize(width: 360, height: 480)
            ShellState.shared.mainWindow = w
            ShellState.shared.refreshFocus()
        }
        return v
    }
    func updateNSView(_ view: NSView, context: Context) {}
}

/// Opening the terminal grows the window to max(current, 1040) wide when the screen allows and raises the
/// minimum to 820 × 480; closing restores the previous width if the user has not resized since (§5.1).
@MainActor enum ShellWindowSizer {
    private static var widthBefore: CGFloat?
    private static var grownFrame: NSRect?

    private static var isPreview: Bool { ProcessInfo.processInfo.environment["AIRSHIP_PREVIEW"] == "1" }

    static func terminalOpened() {
        guard !isPreview, let w = ShellState.shared.mainWindow, !w.styleMask.contains(.fullScreen), w.frame.width < ShellState.splitFrom else { return }
        let screen = w.screen?.visibleFrame ?? NSScreen.main?.visibleFrame ?? NSRect(x: 0, y: 0, width: 1440, height: 900)
        w.minSize = NSSize(width: min(820, screen.width), height: 480)
        let target = min(max(w.frame.width, 1040), screen.width)
        guard target > w.frame.width else { return }
        widthBefore = w.frame.width
        var f = w.frame
        f.size.width = target
        if f.maxX > screen.maxX { f.origin.x = max(screen.minX, screen.maxX - target) }
        grownFrame = f
        w.setFrame(f, display: true, animate: !Motion.reduced)
    }

    static func terminalClosed() {
        guard !isPreview, let w = ShellState.shared.mainWindow else { return }
        w.minSize = NSSize(width: 360, height: 480)
        if let before = widthBefore, let grown = grownFrame, w.frame.size == grown.size, !w.styleMask.contains(.fullScreen) {
            var f = w.frame; f.size.width = before
            w.setFrame(f, display: true, animate: !Motion.reduced)
        }
        widthBefore = nil; grownFrame = nil
    }
}

/// Settings in its own window (§5.1, §6.10): 720 wide, height 480–800, reopens on the last pane. Secondary
/// sheets (Permissions, Models) present on this window while it is open.
@MainActor final class ShellSettingsWindow: NSObject, NSWindowDelegate {
    static let shared = ShellSettingsWindow()
    private var window: NSWindow?
    private weak var store: AirshipStore?

    func set(open: Bool, store: AirshipStore) {
        self.store = store
        if open { show(store) } else { window?.orderOut(nil) }
    }

    private func show(_ store: AirshipStore) {
        // Already open: front it without rebuilding (the pane keeps its scroll and fields).
        if let window, window.isVisible { window.makeKeyAndOrderFront(nil); return }
        @Bindable var store = store
        let root = SettingsView().environment(store)
            .sheet(item: $store.sheet) { sheet in appSheetView(sheet, store: store).environment(store) }
            .environment(\.sheetPresenterWidth, 720)
            .frame(minWidth: 720, maxWidth: 720, minHeight: 480, maxHeight: 800)
        if let window {
            window.contentView = NSHostingView(rootView: AnyView(root))
        } else {
            let w = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 720, height: 560), styleMask: [.titled, .closable, .resizable, .fullSizeContentView], backing: .buffered, defer: false)
            w.title = "Settings"
            w.titlebarAppearsTransparent = true
            w.isReleasedWhenClosed = false
            w.minSize = NSSize(width: 720, height: 480); w.maxSize = NSSize(width: 720, height: 800)
            w.contentView = NSHostingView(rootView: AnyView(root))
            w.setFrameAutosaveName("AirshipSettings")
            w.delegate = self
            w.backgroundColor = P.nsColor("canvas")
            if w.frame.origin == .zero { w.center() }
            window = w
        }
        window?.appearance = Appearance.current.nsAppearance
        window?.makeKeyAndOrderFront(nil)
    }

    func windowWillClose(_ notification: Notification) {
        store?.settingsOpen = false
    }
}
