import SwiftUI
import AppKit
import Network

@main enum Launcher {
    @MainActor static func main() {
        BundledResources.checkIfRequested()
        if CommandLine.arguments.contains(TmuxHost.flag) { TmuxHost.runServer() }
        if ProcessInfo.processInfo.environment["AIRSHIP_PREVIEW"] == "1" { PreviewWindow.prepareProcess() }
        if ProcessInfo.processInfo.environment["AIRSHIP_PREVIEW"] == "1", ProcessInfo.processInfo.environment["AIRSHIP_THEME_AUDIT"] == "1" {
            let failures = AppThemes.validationFailures()
            for failure in failures { print(failure) }
            print("\(AppThemes.all.count) themes · \(failures.count) palette failures")
            exit(failures.isEmpty ? 0 : 3)
        }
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
            RootView().environment(store)
                .task { delegate.store = store; await store.launch(); delegate.install(); PreviewWindow.showIfRequested(store: store) }
        }
        .windowToolbarStyle(.unified)
        .defaultSize(width: 1180, height: 760)
        .commands {
            // View › Show/Hide Sidebar (⌃⌘S) from the system.
            SidebarCommands()
            ShellMenus(store: store)
        }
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
        // One Edit › Undo: visible unit recovery takes priority; permission recovery yields to editors.
        CommandGroup(replacing: .undoRedo) {
            let canUndo = ShellActions.enabled(.undoAction, store)
            Button(canUndo ? (store.toast?.undoLabel ?? "Undo") : "Undo") {
                if ShellActions.enabled(.undoAction, store) { ShellActions.perform(.undoAction, store) }
                else { NSApp.sendAction(Selector(("undo:")), to: nil, from: nil) }
            }.chord(Shortcuts.key(.undoAction))
            Button("Redo") { NSApp.sendAction(Selector(("redo:")), to: nil, from: nil) }.keyboardShortcut("z", modifiers: [.shift, .command])
        }
        CommandGroup(after: .pasteboard) {
            Divider()
            item(.copyCommand)
            item(.copyLastReply)
            Divider()
            item(.findNext)
            item(.findPrevious)
            item(.historySearch)
            item(.savedDrafts)
        }
    }

    @CommandsBuilder private var unitAndHost: some Commands {
        CommandMenu("Unit") {
            item(.openTerminal)
            item(.openShell)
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
                        if let (host, u) = current { store.sheet = .move(PendingMove(source: MoveSource(host: host, name: u.displayName, unitID: u.unit_id), to: h)) }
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
            item(.focusComposer)
            item(.chatLatest)
            item(.chatEarlier)
            item(.sessionNext)
            item(.sessionPrevious)
            Divider()
            item(.nextUnit)
            item(.previousUnit)
            let units = ShellActions.visualUnits(store).prefix(9)
            if !units.isEmpty {
                Divider()
                ForEach(Array(units.enumerated()), id: \.offset) { i, pair in
                    Button(pair.1.displayName) { ShellActions.perform(.unitN, store, n: i + 1) }
                        .keyboardShortcut(KeyEquivalent(Character("\(i + 1)")), modifiers: Shortcuts.find(.unitN).chord!.mods.event)
                }
            }
            if store.hosts.count > 1 {
                Divider()
                ForEach(Array(store.hosts.prefix(7).enumerated()), id: \.offset) { i, h in
                    Button(store.label(h)) { ShellActions.perform(.hostN, store, n: i + 1) }
                        .keyboardShortcut(KeyEquivalent(Character("\(i + 1)")), modifiers: Shortcuts.find(.hostN).chord!.mods.event)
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
            Menu("Theme") {
                Button("Sync with OS") { ThemeState.shared.choose("sync") }
                Divider()
                ForEach(AppThemes.all) { theme in
                    Button(theme.name) { ThemeState.shared.choose(theme.id) }
                }
            }
            item(.chatMode)
            item(.toolToggle)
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

/// The main window: a `NavigationSplitView` with the source-list sidebar and a detail driven by its selection,
/// a unified toolbar carrying the selected unit's actions, New and Search, and the sidebar's filter field (⌘F).
/// First-run setup takes the whole window until it is done.
struct RootView: View {
    @Environment(AirshipStore.self) var store
    @State private var shell = ShellState.shared
    @State private var windowWidth: CGFloat?
    @FocusState private var searchFocused: Bool

    var body: some View {
        @Bindable var store = store
        @Bindable var shell = shell
        Group {
            if let step = store.onboarding {
                Onboarding(step: step)
                    .navigationTitle("Set Up Airship")
                    .frame(minWidth: 640, minHeight: 440)
            } else if store.mock && GuidedTour.shared.step == 5 {
                SettingsView()
            } else {
                NavigationSplitView(columnVisibility: $shell.columns) {
                    SidebarView(filterFocus: $searchFocused)
                        .modifier(ASidePanelInsets())
                        .modifier(ASidebarBackground())
                        .navigationSplitViewColumnWidth(min: 220, ideal: 260, max: 380)
                } detail: {
                    DetailView()
                        // The native inspector consumes detail width too. A fixed 440 pt
                        // minimum over-constrains narrow three-column windows.
                        .frame(minWidth: 0, maxWidth: .infinity)
                        .navigationTitle(titleBinding)
                        .toolbar { ShellToolbar() }
                        .safeAreaInset(edge: .top, spacing: 0) {
                            ConnectionStatus(host: store.feedUp ? store.terminal?.host : nil)
                        }
                        .overlay(alignment: .bottom) { toast }
                }
                .modifier(ExplorerPresentation(fullHeight: true))
                .frame(minWidth: 700, minHeight: 440)
            }
        }
        .tint(P.accent)
        .foregroundStyle(P.text)
        .font(AType.body.font)
        .modifier(AWindowBackground())
        .background(ShellWindowAccessor())
        .overlay { if store.paletteOpen { paletteStage } }
        .overlay(alignment: .bottom) { if GuidedTour.shared.invitation { TourInvitation().padding(20) } }
        .overlay { if GuidedTour.shared.active && GuidedTour.shared.step != 5 { TourStage().ignoresSafeArea() } }
        .onChange(of: store.onboarding) { old, new in
            if old != nil && new == nil && !store.mock { GuidedTour.shared.offer() }
        }
        .sheet(item: Binding(get: { store.settingsOpen ? nil : store.sheet }, set: { store.sheet = $0 })) { sheet in appSheetView(sheet, store: store).environment(store) }
        // Sheets clamp to the window they are attached to (§3.12).
        .environment(\.sheetPresenterWidth, windowWidth)
        .onGeometryChange(for: CGFloat.self) { $0.size.width } action: { windowWidth = $0 }
        .onChange(of: store.terminal) { _, term in
            if let term { shell.lastTerminal = term }
            // Closing the terminal (⌘W) shows the page again; the selection follows so ⌘⏎ answers there.
            else if store.pendingSession == nil, case .unit? = shell.selection { shell.panel.id = RowID.page(shell.page).key }
            else if store.pendingSession == nil, case .pane? = shell.selection { shell.panel.id = RowID.page(shell.page).key }
        }
        .onChange(of: store.settingsOpen) { _, open in ShellSettingsWindow.shared.set(open: open, store: store) }
        .onChange(of: searchFocused) { _, value in shell.filterFocused = value }
        .onReceive(NotificationCenter.default.publisher(for: .airshipFocusFilter)) { _ in
            if shell.sidebarHidden { shell.columns = .all }
            searchFocused = true
        }
        .onReceive(NotificationCenter.default.publisher(for: .airshipFocusList)) { _ in
            if shell.sidebarHidden { shell.columns = .all }
            if let w = shell.mainWindow ?? PreviewWindow.window, let outline = Self.sidebarTable(in: w.contentView) { w.makeFirstResponder(outline) }
        }
    }

    /// The single window title names what the detail shows; state stays in Details and tooltips.
    private var title: String {
        if let session = store.pendingSession { return "New " + session.state.kind }
        if let t = store.terminal { return t.title }
        return shell.page.title
    }
    private var titleBinding: Binding<String> {
        Binding(get: { title }, set: { renameShownUnit($0) })
    }
    private func renameShownUnit(_ proposed: String) {
        let name = proposed.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !store.mock, store.pendingSession == nil, let target = store.terminal, let unit = store.unitForDisplay(target),
              store.canMutate(target.host), !name.isEmpty, name != unit.displayName else { return }
        let host = target.host
        Task { await store.action(["rename", unit.commandTarget, name], host: host, silent: true) }
    }

    /// The sidebar's outline view (the first table view down the leading edge).
    static func sidebarTable(in view: NSView?) -> NSTableView? {
        guard let view else { return nil }
        if let table = view as? NSTableView { return table }
        for sub in view.subviews { if let t = sidebarTable(in: sub) { return t } }
        return nil
    }

    /// The ⌘K palette over a scrim; clicking the scrim closes it (§3.18).
    private var paletteStage: some View {
        // The palette draws its own scrim and sizes its card to min(560, width - 32); it gets the whole window,
        // with no horizontal padding, so the scrim runs edge to edge.
        CommandPaletteView().padding(.top, GuidedTour.shared.step == 2 ? 44 : 48).frame(maxWidth: .infinity, maxHeight: .infinity).transition(Motion.enter)
    }

    /// Bottom-centre of the detail, 480 wide at most (§3.14).
    @ViewBuilder private var toast: some View {
        if let t = store.toast {
            // Errors `bad`; an armed two-step confirm `warn`; everything else is a success in `ok` (§3.14).
            AToast(tone: t.error ? .bad : ShellState.shared.armed != nil ? .warn : .ok, message: t.message, hint: t.hint, command: t.command,
                   actions: t.undo != nil ? [AToastAction(t.undoLabel, key: Shortcuts.key(.undoAction)) { ShellActions.perform(.undoAction, store) }] : t.retry.map { [AToastAction(t.retryLabel, action: $0)] } ?? [],
                   onClose: { store.toast = nil; ShellState.shared.armed = nil })
                .frame(maxWidth: 480)
                .padding(.horizontal, 20).padding(.bottom, 16)
        }
    }
}

/// The window toolbar: the selected unit's actions (Explorer, Details, Restart, Move…, Stop), Accept All on the
/// Needs You page, then New (⌘N; its menu picks the kind) and Search (⌘K).
struct ShellToolbar: ToolbarContent {
    @Environment(AirshipStore.self) private var store

    @ToolbarContentBuilder private var sessionControls: some ToolbarContent {
        if let draft = store.pendingSession, draft.target == nil {
            ToolbarItem(placement: .primaryAction) {
                DraftModeControl(session: draft)
            }.airshipToolbarChrome()
        }
    }

    @ToolbarContentBuilder private var activeSessionControls: some ToolbarContent {
        let shell = ShellState.shared
        if let target = store.terminal {
            ToolbarItem(placement: .primaryAction) {
                HStack(spacing: 6) {
                    if !target.isPane {
                        ASegmented(["Chat", "Terminal"], selection: Binding(get: { store.terminalModes[target.id] == true ? "Terminal" : "Chat" }, set: { store.terminalModes[target.id] = $0 == "Terminal" }), size: compactToolbarSize)
                            .frame(width: Space.scaled(AWindowChrome.usesNativeSurfaces ? 172 : 148)).help(Shortcuts.help("Switch Chat / Terminal", .chatMode))
                    }
                    if let u = store.units.first(where: { $0.0 == target.host && $0.1.displayName == target.target })?.1 {
                        ChatUnitMenu(term: target, unit: u).tourAnchor(.details)
                        if store.terminalModes[target.id] == true {
                            AButton("Stop", kind: .destructive, size: compactToolbarSize, key: Shortcuts.key(.stop), prominentKey: true, help: "Stop; Restart resumes this unit") { UnitActions.stop(target.host, u, store) }
                        }
                    }
                }
            }.airshipToolbarChrome()
        } else if store.terminal == nil, shell.page == .needsYou, ShellActions.recommendations(store).count >= 2 {
            ToolbarItem(placement: .primaryAction) {
                AButton("Accept all (\(ShellActions.recommendations(store).count))", kind: toolbarButtonKind, size: compactToolbarSize,
                        help: Shortcuts.help("Accept every recommendation", .acceptAll)) { ShellActions.perform(.acceptAll, store) }
            }.airshipToolbarChrome()
        }
    }

    var body: some ToolbarContent {
        sessionControls
        activeSessionControls
        ToolbarItem(placement: .primaryAction) {
            HStack(spacing: 2) {
                AButton("New", kind: toolbarButtonKind, size: .md, help: Shortcuts.help("New orchestrator", .new)) {
                    ShellActions.perform(.new, store)
                }
                AIconMenu(symbol: "chevron.down", help: "New session kind") {
                    Button("Orchestrator  ⌘N") { store.beginNew("orchestrator") }
                    Button("Agent  ⌥⌘N") { store.beginNew("agent") }
                    Button("Lane  ⌃⌘N") { store.beginNew("lane") }
                }
            }.disabled(store.launchBusy)
            .tourAnchor(.new)
        }.airshipToolbarChrome()
        ToolbarItem(placement: .primaryAction) {
            AIconButton(.search, size: .md, help: Shortcuts.help("Search and commands", .palette)) { store.paletteOpen = true }.tourAnchor(.palette)
        }.airshipToolbarChrome()
        if store.terminal != nil, !AWindowChrome.usesNativeSurfaces || !store.explorerOpen {
            ToolbarItem(placement: .primaryAction) { ExplorerToggle() }.airshipToolbarChrome()
        }
    }

    private var compactToolbarSize: AButtonSize { AWindowChrome.usesNativeSurfaces ? .md : .sm }
    private var toolbarButtonKind: AButtonKind { AWindowChrome.usesNativeSurfaces ? .quiet : .secondary }
}

/// The sheet a `store.sheet` value presents; shared by the main window and the Settings window.
@MainActor @ViewBuilder func appSheetView(_ sheet: AppSheet, store: AirshipStore) -> some View {
    switch sheet {
    case .removeHost(let h): RemoveHostSheet(host: store.inventory.first { $0.id == h } ?? InventoryHost(id: h))
    case .permissions(let h): PermissionsSheet(host: h, mode: store.permissions(h)?.mode)
    case .permissionUndo(let h, let mode): PermissionsSheet(host: h, mode: mode, currentMode: store.permissions(h)?.mode)
    case .models(let h, let u): ModelPickers(host: h, unit: u)
    case .addHost: AddHostSheet()
    case .hostHealth(let host): HostHealthSheet(host: host)
    case .move(let pending): MoveSheet(pending: pending)
    case .evacuate(let h): EvacuateSheet(host: h)
    case .details(let id): MoveDetailView(id: id)
    case .checks(let checks): ChecksSheet(checks: checks)
    case .shortcuts: ShortcutsSheet()
    case .historySearch: HistorySearchSheet(search: store.historySearch)
    case .savedDrafts: SavedDraftsSheet()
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
            if !AWindowChrome.usesNativeSurfaces { w.titlebarAppearsTransparent = true }
            w.backgroundColor = P.nsColor("canvas")
            ShellState.shared.mainWindow = w
            ShellState.shared.refreshFocus()
        }
        return v
    }
    func updateNSView(_ view: NSView, context: Context) { view.window?.backgroundColor = P.nsColor("canvas") }
}

/// Settings in its own window (§5.1, §6.10): 720 wide, height 480–800, reopens on the last pane. Secondary
/// sheets (Permissions, Model & context) present on this window while it is open.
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
        window?.appearance = ThemeState.shared.nsAppearance
        window?.makeKeyAndOrderFront(nil)
    }

    func windowWillClose(_ notification: Notification) {
        store?.settingsOpen = false
    }
}

private struct DraftModeControl: View {
    @Environment(AirshipStore.self) private var store
    let session: SessionLaunch
    var body: some View {
        ASegmented(["Chat", "Terminal"], selection: Binding(get: { "Chat" }, set: { value in
            if value == "Terminal" { Task { await store.launchDraft(session, terminal: true) } }
        }), size: .sm)
            .frame(width: Space.scaled(172)).disabled(session.busy)
            .help(Shortcuts.help("Start this session in Terminal", .chatMode))
    }
}
