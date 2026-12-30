import SwiftUI
import AppKit

struct SidebarView: View {
    @Environment(AirshipStore.self) private var store
    @State private var shell = ShellState.shared
    @State private var listID = UUID()
    var filterFocus: FocusState<Bool>.Binding

    var body: some View {
        GeometryReader { geometry in
            sourceList.frame(width: geometry.size.width, height: geometry.size.height, alignment: .topLeading)
        }
    }

    private var sourceList: some View {
        let order = SidebarTree.order(store)
        let hosts = SidebarTree.visibleHosts(store)
        let numbers = store.showNumbers ? SidebarTree.shortcutNumbers(store) : [:]
        return ScrollViewReader { proxy in
            List(selection: Binding<String?>(get: { shell.shownKey(store) }, set: { shell.activate($0, store) })) {
                Group {
                    pageRow(.needsYou, count: NeedsYou.items(store).count).tourAnchor(.sidebar)
                    if store.movesEnabled || !PanelNav.moves(store).isEmpty { pageRow(.moves, count: PanelNav.moveCount(store)) }
                    pageRow(.history, count: store.historyCount)
                }
                if store.hosts.isEmpty {
                    Text(store.connection == .connected ? "No machines yet" : store.connection.title).font(.appSystem(size: 11)).foregroundStyle(P.text2)
                        .listRowInsets(EdgeInsets(top: Space.x8, leading: 0, bottom: 0, trailing: 0))
                }
                ForEach(hosts, id: \.self) { SidebarHostSection(host: $0, numbers: numbers) }
                if store.filterActive, hosts.isEmpty, !store.hosts.isEmpty {
                    Text("No matches for “\(shell.filterText)”").foregroundStyle(P.text2)
                }
            }
            .listStyle(.sidebar)
            .buttonStyle(.plain)
            .environment(\.defaultMinListRowHeight, Space.sidebarRowHeight)
            .scrollContentBackground(.hidden)
            .contentMargins(.horizontal, 0, for: .scrollContent)
            .modifier(ASidebarBackground())
            .background(AListChrome(sidebarVisible: !shell.sidebarHidden))
            .onAppear {
                shell.panel.scrollers[listID] = { key in DispatchQueue.main.async { withAnimation(Motion.reduced ? nil : Motion.panel) { proxy.scrollTo(key, anchor: .center) } } }
                shell.panel.order = order
            }
            .onDisappear { shell.panel.scrollers[listID] = nil }
            .onChange(of: order) { _, o in shell.panel.order = o }
        }
        .safeAreaInset(edge: .top, spacing: 0) {
            SidebarFilter(text: $shell.filterText, focused: filterFocus)
                .padding(.horizontal, 16).padding(.bottom, Space.x12)
        }
        .safeAreaInset(edge: .bottom, spacing: 0) {
            VStack(spacing: 0) {
                UsageIndicator()
                if !store.feedUp { reconnecting }
            }
        }
    }

    private func pageRow(_ page: SidebarPage, count: Int) -> some View {
        HStack(spacing: 8) {
            Text(page.title).font(.appSystem(size: 13, weight: .regular)).lineLimit(1).truncationMode(.tail)
            Spacer(minLength: 4)
            if count > 0 { ACount(count: count, tone: page == .history ? .neutral : .warn) }
        }
        .modifier(ASidebarRow(selected: shell.shownKey(store) == RowID.page(page).key))
        .tag(RowID.page(page).key)
        .id(RowID.page(page).key)
    }

    private var reconnecting: some View {
        HStack(spacing: 6) {
            ProgressView().controlSize(.small)
            Text(store.connection.title).font(AType.small.font).foregroundStyle(P.text2).lineLimit(1)
            Spacer(minLength: 0)
        }
        .padding(.horizontal, 16).padding(.vertical, 10)
        .help("The status feed is restarting · rows show their last state")
    }
}

enum SidebarGroup { case host(String), parent(String), panes(String) }

@MainActor enum SidebarTree {
    static func isOpen(_ group: SidebarGroup, _ s: AirshipStore) -> Bool {
        let shell = ShellState.shared
        if s.filterActive { return true }
        switch group {
        case .host(let host): return !shell.collapsedHosts.contains(host)
        case .parent(let key): return shell.expandedParents.contains(key)
        case .panes(let host): return shell.openPanes.contains(host)
        }
    }
    static func setOpen(_ group: SidebarGroup, _ open: Bool, _ s: AirshipStore) {
        let shell = ShellState.shared
        guard !s.filterActive else { return }
        switch group {
        case .host(let host): if open { shell.collapsedHosts.remove(host) } else { shell.collapsedHosts.insert(host) }
        case .parent(let key): if open { shell.expandedParents.insert(key) } else { shell.expandedParents.remove(key) }
        case .panes(let host): if open { shell.openPanes.insert(host) } else { shell.openPanes.remove(host) }
        }
    }
    static func toggle(_ group: SidebarGroup, _ s: AirshipStore) { setOpen(group, !isOpen(group, s), s) }
    static func tree(_ host: String, _ s: AirshipStore) -> SessionTree {
        SessionTree(units: s.frames[host]?.units ?? [], host: host, roll: s.laneRoll)
    }
    static func rows(_ host: String, _ s: AirshipStore) -> [SessionTree.Row] {
        tree(host, s).rows(expanded: ShellState.shared.expandedParents,
                          matching: s.filterActive ? { s.matchesFilter(any: [$0.displayName, $0.visibleTitle]) } : nil)
    }
    static func panes(_ host: String, _ s: AirshipStore) -> [OtherPane] {
        (s.frames[host]?.other ?? []).filter { s.matchesFilter($0.title) }
    }
    static func visibleHosts(_ s: AirshipStore) -> [String] {
        s.hosts.filter { !s.filterActive || !rows($0, s).isEmpty || !panes($0, s).isEmpty }
    }
    static func handleDisclosure(_ event: NSEvent, _ s: AirshipStore) -> Bool {
        guard ShellState.shared.sidebarFocused, Mods(event.modifierFlags).isEmpty,
              event.keyCode == 123 || event.keyCode == 124 else { return false }
        return disclose(event.keyCode == 124, s)
    }
    static func disclose(_ expanded: Bool, _ s: AirshipStore) -> Bool {
        let shell = ShellState.shared
        switch shell.selection {
        case .host(let host)?:
            setOpen(.host(host), expanded, s)
            return true
        case .unit(let host, let name)?:
            let key = host + ":" + name, home = s.laneRoll.homes[key] ?? host, tree = tree(home, s)
            if let row = rows(home, s).first(where: { $0.key == key }), row.childCount > 0,
               expanded || isOpen(.parent(key), s) {
                setOpen(.parent(key), expanded, s)
                return true
            }
            if !expanded, let parent = tree.units.first(where: { $0.key == tree.parent(of: key) }) {
                shell.activate(RowID.unit(host: parent.host, name: parent.unit.displayName).key, s, focusTerminal: false)
                return true
            }
        case .pane(let host, _)?:
            setOpen(.panes(host), expanded, s)
            return true
        default: break
        }
        return false
    }
    static func reveal(_ host: String, _ name: String, _ s: AirshipStore) {
        let key = host + ":" + name
        let home = s.laneRoll.homes[key] ?? host, tree = tree(home, s)
        guard tree.units.contains(where: { $0.key == key }) else { return }
        setOpen(.host(home), true, s)
        if tree.isInLanesGroup(key) { setOpen(.parent(tree.lanesKey), true, s) }
        var parent = tree.parent(of: key)
        while let owner = parent {
            setOpen(.parent(owner), true, s)
            parent = tree.parent(of: owner)
        }
    }
    static func visibleUnits(_ s: AirshipStore) -> [(String, Unit)] {
        s.hosts.flatMap { host in
            isOpen(.host(host), s) ? rows(host, s).map { ($0.host, $0.unit) } : []
        }
    }
    static func shortcutNumbers(_ s: AirshipStore) -> [RowID: Int] {
        Dictionary(visibleUnits(s).prefix(9).enumerated().map { index, pair in
            (.unit(host: pair.0, name: pair.1.displayName), index + 1)
        }, uniquingKeysWith: { first, _ in first })
    }
    static func order(_ s: AirshipStore) -> [String] {
        s.hosts.flatMap { host -> [String] in
            guard isOpen(.host(host), s) else { return [] }
            var keys = rows(host, s).map { RowID.unit(host: $0.host, name: $0.unit.displayName).key }
            if isOpen(.panes(host), s) {
                keys += panes(host, s).map { RowID.pane(host: host, ref: $0.paneRef).key }
            }
            return keys
        }
    }
}

struct SidebarHostSection: View {
    @Environment(AirshipStore.self) private var store
    let host: String
    let numbers: [RowID: Int]

    var body: some View {
        let shell = ShellState.shared
        let status = store.frames[host]
        let trouble = HostTrouble.of(host, store)
        let selected = shell.shownKey(store)
        let tree = SidebarTree.tree(host, store)
        let rows = (SidebarTree.isOpen(.host(host), store) ? SidebarTree.rows(host, store) : []).map { (key: RowID.unit(host: $0.host, name: $0.unit.displayName).key, row: $0) }
        Group {
            SidebarHostHeader(host: host, trouble: trouble)
                .padding(.top, Space.x8)
                .listRowInsets(EdgeInsets(top: 0, leading: 0, bottom: 0, trailing: 0))
                .listRowBackground(Color.clear)
            if SidebarTree.isOpen(.host(host), store) {
            notices(status)
            if status == nil {
                HStack(spacing: 6) { ProgressView().controlSize(.small); Text("Loading…").foregroundStyle(P.text2) }
            } else {
                ForEach(rows.filter { !$0.row.inLanesGroup }, id: \.key) { entry in
                    unitRow(entry.row, selected: selected)
                }
                let lanes = tree.unownedLanes.count, lanesOpen = SidebarTree.isOpen(.parent(tree.lanesKey), store)
                if (!store.filterActive && lanes > 0) || rows.contains(where: { $0.row.inLanesGroup }) {
                    HStack(spacing: 8) {
                        Text("Started by you").font(AType.small.font).foregroundStyle(P.text2)
                        Spacer(minLength: 4)
                        if !lanesOpen, tree.heldUnowned > 0 { AttentionBadge(count: tree.heldUnowned) }
                        Text(String(lanes)).font(.appSystem(size: 11)).monospacedDigit().foregroundStyle(P.text3)
                        SidebarDisclosure(open: lanesOpen, label: "Started by you", locked: store.filterActive) {
                            SidebarTree.toggle(.parent(tree.lanesKey), store)
                        }
                    }
                    .listRowBackground(Color.clear)
                    ForEach(rows.filter { $0.row.inLanesGroup }, id: \.key) { entry in
                        unitRow(entry.row, selected: selected)
                    }
                }
                ForEach(arriving(status), id: \.id) { move in
                    Label {
                        HStack(spacing: 6) {
                            Text(move.unit.map { $0.components(separatedBy: ":").last ?? $0 } ?? "unit").lineLimit(1)
                            Spacer(minLength: 4)
                            Text(MovePhase.label(move.phase)).font(AType.small.font).foregroundStyle(P.text3).lineLimit(1)
                        }
                    } icon: {
                        StatusGlyph(info: ActivityInfo(activity: .moving))
                    }
                    .foregroundStyle(P.text2)
                    .help("Arriving from \(move.from.map { store.label($0) } ?? "another host") · \(MovePhase.label(move.phase))")
                }
                if trouble == nil, tree.isEmpty, (status?.other ?? []).isEmpty, !store.allHostsEmpty, !store.filterActive {
                    Text("No threads").font(.appSystem(size: 12)).foregroundStyle(P.text3)
                        .frame(minHeight: Space.scaled(24)).padding(.leading, 8)
                        .listRowInsets(EdgeInsets(top: 0, leading: 0, bottom: 0, trailing: 0)).listRowBackground(Color.clear)
                }
                panes(status)
            }
            }
        }
    }

    private func unitRow(_ row: SessionTree.Row, selected: String) -> some View {
        let unit = row.unit
        let id = RowID.unit(host: row.host, name: unit.displayName)
        let decisions = (store.frames[row.host]?.decisions ?? []).filter { ($0.status == nil || $0.status == "open") && $0.asker?.unit == unit.displayName }
        return UnitSidebarRow(host: row.host, unit: unit, childCount: row.childCount, hold: row.hold, heldBelow: row.heldBelow, away: row.host != host,
                              attention: max(decisions.count + (unit.blocked != nil ? 1 : 0), row.hold == nil ? 0 : 1), stale: store.isStale(row.host),
                              shortcutNumber: numbers[id]).equatable()
            .padding(.leading, CGFloat(row.depth) * 16)
            .modifier(ASidebarRow(selected: selected == id.key)).tag(id.key).id(id.key)
    }

    private func arriving(_ status: HostStatus?) -> [MoveRecord] {
        (status?.moves ?? []).filter { $0.to == host && !$0.isTerminal && $0.state != "done" && store.matchesFilter(any: [$0.unit, $0.from, $0.to]) }
    }

    @ViewBuilder private func notices(_ status: HostStatus?) -> some View {
        if let f = status?.framework, let code = ["framework_missing", "framework_incompatible"].first(where: { f.warningCodes.contains($0) }) {
            Label("Framework unavailable", systemImage: "puzzlepiece.extension")
                .foregroundStyle(P.text2)
                .help((f.warningMessage(code) ?? "The framework was not found on \(store.label(host)), so lane roles are off until it is installed or compatible") + " · Settings › Defaults")
                .contextMenu { PanelMenuItems(items: [AMenuItem("Framework Settings…") { store.settingsTab = "Defaults"; store.settingsOverridesOpen = true; store.settingsOpen = true }]) }
        }
    }

    @ViewBuilder private func panes(_ status: HostStatus?) -> some View {
        let shell = ShellState.shared
        let panes = SidebarTree.panes(host, store)
        let selected = shell.shownKey(store)
        if !panes.isEmpty {
            let truncated = status?.truncated == true || status?.tmux?.truncated == true
            Button {
                SidebarTree.toggle(.panes(host), store)
            } label: {
            HStack(spacing: 8) {
                Text("Other Terminals").foregroundStyle(P.text2).lineLimit(1).truncationMode(.tail)
                Spacer(minLength: 4)
                Image(systemName: "chevron.right").font(.appSystem(size: 9, weight: .medium))
                    .rotationEffect(.degrees(SidebarTree.isOpen(.panes(host), store) ? 90 : 0)).foregroundStyle(P.text3)
                    .frame(width: 20, height: Space.scaled(24))
                ACount(count: panes.count, suffix: truncated ? "+" : "")
            }
            }
            .buttonStyle(.plain)
            .disabled(store.filterActive)
            .modifier(ASidebarRow(selected: false))
            .selectionDisabled()
            .help("Terminal sessions on \(store.label(host)) outside Airship. Select a row to attach.")
            if SidebarTree.isOpen(.panes(host), store) {
                ForEach(panes, id: \.paneRef) { pane in
                    let key = RowID.pane(host: host, ref: pane.paneRef).key
                    PaneSidebarRow(host: host, pane: pane)
                        .padding(.leading, 16)
                        .modifier(ASidebarRow(selected: selected == key)).tag(key).id(key)
                        .onTapGesture { shell.activate(key, store, focusTerminal: true) }
                }
            }
        }
    }
}

struct UnitSidebarRow: View, Equatable {
    @Environment(AirshipStore.self) private var store
    let host: String
    let unit: Unit
    var childCount = 0
    var hold: LaneHold?
    var heldBelow = 0
    var away = false
    var attention = 0
    var stale = false
    var shortcutNumber: Int?
    @State private var details = false

    static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.host == rhs.host && lhs.unit == rhs.unit && lhs.childCount == rhs.childCount && lhs.hold == rhs.hold && lhs.heldBelow == rhs.heldBelow && lhs.away == rhs.away && lhs.attention == rhs.attention && lhs.stale == rhs.stale && lhs.shortcutNumber == rhs.shortcutNumber
    }

    private var displayedActivity: ActivityPresentation? { store.activityForDisplay(host, unit.displayName) }
    private var activity: String? { displayedActivity?.value ?? unit.activity }
    private var activitySince: Double? { if let displayedActivity { return displayedActivity.since }; return unit.since }
    private var rowID: RowID { .unit(host: host, name: unit.displayName) }
    private var source: MoveSource { MoveSource(host: host, name: unit.displayName, unitID: unit.unit_id) }

    var body: some View {
        HStack(spacing: 8) {
            StatusGlyph(info: ActivityInfo(activity, reason: unit.reason, since: activitySince, runtime: unit.runtime, staleNote: stale ? "Host not reporting" : nil), role: unit.roleName)
            HStack(spacing: 6) {
                Text(unit.visibleTitle).help(unit.visibleTitle + " · " + unit.displayName).accessibilityLabel(unit.visibleTitle + " · " + unit.displayName).font(.appSystem(size: 13, weight: .regular)).lineLimit(1).truncationMode(.tail)
                    .frame(minWidth: 0, maxWidth: .infinity, alignment: .leading)
                    .foregroundStyle(stale ? AnyShapeStyle(P.text2) : AnyShapeStyle(P.text))
                if let account = unit.account, let runtime = unit.runtime, LaunchResolver.multipleAccounts(store.launchCatalog.snapshot, host: host, runtime: runtime) {
                    Text(AccountID.name(account)).font(.appSystem(size: 10)).foregroundStyle(P.text3).lineLimit(1)
                        .padding(.horizontal, 5).frame(height: 15).background(P.inset, in: Capsule())
                        .help(store.launchCatalog.snapshot.account(host: host, id: account)?.identity ?? account)
                        .accessibilityLabel("Account " + AccountID.name(account))
                }
                if away { Text(store.label(host)).font(.appSystem(size: 10)).foregroundStyle(P.text3).lineLimit(1).help("Runs on " + store.label(host)) }
                if let hold { Text(hold.label).font(.appSystem(size: 10)).foregroundStyle(P.warnFg).lineLimit(1).help(hold.detail) }
                if let shortcutNumber {
                    Text("⌘\(shortcutNumber)").font(.appSystem(size: 11)).foregroundStyle(P.text2)
                }
                if childCount > 0 {
                    if heldBelow + (hold == nil ? 0 : 1) > 0 { AttentionBadge(count: heldBelow + (hold == nil ? 0 : 1)) }
                    Text(String(childCount)).font(.appSystem(size: 11)).monospacedDigit().foregroundStyle(P.text3)
                    SidebarDisclosure(open: SidebarTree.isOpen(.parent(host + ":" + unit.displayName), store), label: unit.visibleTitle, locked: store.filterActive) {
                        SidebarTree.toggle(.parent(host + ":" + unit.displayName), store)
                    }
                } else if shortcutNumber == nil, attention > 0 {
                    AttentionBadge(count: attention)
                } else if shortcutNumber == nil, let age {
                    Text(age).font(.appSystem(size: 11, design: .monospaced)).foregroundStyle(P.text3).frame(width: Space.scaled(28), alignment: .trailing)
                }
            }
        }
        .opacity(activity == "moving" ? 0.55 : 1)
        .help(tooltip)
        .contextMenu {
            PanelMenuItems(items: menuHead)
            if store.movesEnabled { Menu("Move To") { PanelMenuItems(items: moveItems) }.disabled(!unit.isDraggable || store.hosts.count < 2) }
            PanelMenuItems(items: menuTail)
        }
        .popover(isPresented: $details, arrowEdge: .trailing) { PanelUnitDetails(host: host, unit: unit) }
        .onChange(of: ShellState.shared.detailsRequest) { _, r in
            if r == rowID, !isOpen { ShellState.shared.detailsRequest = nil; details = true }
        }
        .onChange(of: details) { _, open in if KeyRouter.debug { NSLog("Airship keys: details %@ %@", rowID.key, open ? "open" : "closed") } }
    }

    private var isOpen: Bool { store.terminal?.host == host && store.terminal?.target == unit.displayName }

    private var age: String? {
        guard let since = activitySince, ["working", "idle", "asked", "starting", "refreshing"].contains(activity ?? "") else { return nil }
        let s = Fmt.elapsed(since: since)
        return s.isEmpty ? nil : s.split(separator: " ").first.map(String.init)
    }

    private var tooltip: String {
        let specs = [unit.runtime.map { $0 == "codex" ? "Codex" : $0 == "claude" ? "Claude" : $0 }, unit.model, unit.effort,
                     unit.ctx_limit.map { l in (unit.ctx_tokens.map { "\(Fmt.tokens($0)) of " } ?? "") + "\(Fmt.tokens(l)) context" }].compactMap { $0 }
        var lines = [ActivityInfo(activity, reason: unit.reason, since: activitySince, runtime: nil).tooltip.components(separatedBy: "\n").first ?? ""]
        if let hold { lines.append(hold.label + ": " + hold.detail) }
        if let message = unit.last_message, unit.reason == nil { lines.append(message) }
        if !specs.isEmpty { lines.append(specs.joined(separator: " · ")) }
        lines.append(contentsOf: UnitChips.items(unit, store).map(\.text))
        lines.append(KeyCap.help("Details", Shortcuts.find(.details).menuEquivalent?.description))
        return lines.joined(separator: "\n")
    }

    private var menuHead: [AMenuItem] {
        var items = [AMenuItem("Open Terminal", key: Shortcuts.find(.openTerminal).menuEquivalent?.description) { ShellState.shared.activate(rowID.key, store, focusTerminal: true) },
                     AMenuItem(Shortcuts.find(.openShell).title) { store.openShell(host, unit.commandTarget, title: unit.displayName) },
                     AMenuItem("Send Message…", key: Shortcuts.key(.sendMessage)) { store.sheet = .send(host, unit) },
                     AMenuItem("Details", key: Shortcuts.find(.details).menuEquivalent?.description) { details = true },
                     AMenuItem("Model…", key: Shortcuts.key(.modelContext)) { store.showModelPicker(host, unit) }]
        if unit.caps?.refresh == true {
            items.append(AMenuItem("Refresh Context", key: Shortcuts.key(.refreshContext)) { store.perform(["refresh", unit.commandTarget], host: host) })
        }
        if unit.caps?.canToggleAuto == true {
            items.append(AMenuItem("Auto Nudges", key: Shortcuts.key(.autoNudges), checked: unit.auto == true) { store.perform(["auto", unit.commandTarget, unit.auto == true ? "off" : "on"], host: host) })
        }
        items.append(AMenuItem("Restart", key: Shortcuts.key(.restart), separatorBefore: true) { store.perform(["restart", unit.commandTarget], host: host) })
        items.append(AMenuItem("Rename title…", key: Shortcuts.key(.rename)) { store.sheet = .rename(host, unit) })
        return items
    }
    private var menuTail: [AMenuItem] {
        var items: [AMenuItem] = []
        if let id = unit.move?.id { items.append(AMenuItem("Move Details", id: "move-details") { store.sheet = .details(id) }) }
        items.append(AMenuItem("Copy Name") { copyText("\(host):\(unit.displayName)") })
        items.append(AMenuItem("Host Permissions…", key: Shortcuts.key(.permissions), separatorBefore: true) { store.sheet = .permissions(host) })
        items.append(AMenuItem("Stop", key: Shortcuts.key(.stop), destructive: true, separatorBefore: true) { UnitActions.stop(host, unit, store) })
        items.append(AMenuItem("Close to History", key: Shortcuts.key(.closeToHistory), destructive: true) { UnitActions.close(host, unit, store) })
        return items
    }
    private var moveItems: [AMenuItem] {
        store.hosts.filter { $0 != host }.map { h in AMenuItem(store.label(h), id: h) { store.sheet = .move(PendingMove(source: source, to: h)) } }
    }
}

struct AttentionBadge: View {
    let count: Int
    var body: some View {
        ACount(count: count, tone: .warn)
            .help(count == 1 ? "1 thing needs you" : "\(count) things need you")
            .accessibilityLabel(count == 1 ? "1 thing needs you" : "\(count) things need you")
    }
}

@MainActor enum UnitChips {
    static func items(_ unit: Unit, _ store: AirshipStore) -> [AChipRow.Item] {
        var items = (unit.framework?.chips ?? []).compactMap { c in c.text.map { AChipRow.Item($0, tone: Tone(c.tone), hint: c.hint, url: c.url.flatMap(URL.init(string:))) } }
        if unit.permissions?.matches_host == false {
            let text = unit.permissions?.exceeds_host == true ? "exceeds host" : unit.permissions?.degraded != nil ? "degraded" : "\(PermissionMark.label(unit.permissions?.mode).lowercased()) · restarts at idle"
            items.append(.init(text, tone: .warn, hint: "The host's permission mode changed; this unit picks it up at its next restart"))
        }
        if unit.hasPending { items.append(.init("model change at idle", tone: .info, hint: "A model or context change applies at the next idle point")) }
        if let warning = unit.model_warning { items.append(.init(warning, tone: .warn)) }
        if let move = unit.move {
            let text = "\(move.role == "dest" ? "from" : "→") \(move.peer.map { store.label($0) } ?? "") · \(MovePhase.label(move.phase))"
            items.append(.init(text, tone: move.state == "frozen" ? .bad : .warn, hint: move.error ?? move.hint ?? "Move \(move.id ?? "") · \(MovePhase.label(move.phase))"))
        }
        if let from = unit.moved_from, Date().timeIntervalSince1970 - (unit.moved_at ?? 0) < 600 { items.append(.init("from \(store.label(from))", hint: "Arrived here \(Fmt.elapsed(since: unit.moved_at)) ago")) }
        for note in unit.move_notes ?? [] { items.append(.init(note, tone: .info)) }
        return items
    }
}

struct PanelUnitDetails: View {
    @Environment(AirshipStore.self) var store
    let host: String
    let unit: Unit
    @State private var copied = false
    var body: some View {
        let info = ActivityInfo(unit.activity, reason: unit.reason, since: unit.since, runtime: unit.runtime)
        VStack(alignment: .leading, spacing: 8) {
            Text(unit.visibleTitle).help(unit.visibleTitle + " · " + unit.displayName).accessibilityLabel(unit.visibleTitle + " · " + unit.displayName).font(AType.heading.font)
            Text(info.tooltip).font(AType.small.font).foregroundStyle(P.text2).fixedSize(horizontal: false, vertical: true)
            let specs = [unit.runtime.map { $0 == "codex" ? "Codex" : $0 == "claude" ? "Claude" : $0 }, unit.model, unit.effort, unit.ctx_limit.map { l in (unit.ctx_tokens.map { "\(Fmt.tokens($0)) of " } ?? "") + Fmt.tokens(l) }].compactMap { $0 }
            if !specs.isEmpty { Text(specs.joined(separator: " · ")).font(AType.small.font).lineLimit(2) }
            if let reason = unit.caps_reason, !reason.isEmpty {
                Text(reason).font(AType.small.font).foregroundStyle(P.text2).fixedSize(horizontal: false, vertical: true)
            }
            if let count = unit.ctx_tokens, let limit = unit.ctx_limit, limit > 0, unit.caps?.refresh == true {
                ProgressView(value: min(1, Double(count) / Double(limit))) { EmptyView() } currentValueLabel: {
                    Text("\(Fmt.tokens(count)) of \(Fmt.tokens(limit)) · refresh at limit (\(unit.ctx_limit_source ?? "unknown source"))").font(AType.caption.font).foregroundStyle(P.text2)
                }
            }
            if let session = unit.session_id {
                HStack(spacing: 6) {
                    Text(session).font(AType.caption.font.monospaced()).foregroundStyle(P.text2).lineLimit(1).truncationMode(.middle)
                    AButton(copied ? "Copied" : "Copy", kind: .link, size: .sm) { copyText(session); copied = true }
                }
            }
            if let started = unit.started { Text("Started \(Fmt.elapsed(since: started)) ago").font(AType.caption.font).foregroundStyle(P.text2) }
            if let dir = unit.dir { Text(dir).font(AType.caption.font.monospaced()).foregroundStyle(P.text2).lineLimit(1).truncationMode(.middle) }
            let chips = UnitChips.items(unit, store)
            if !chips.isEmpty { AChipRow(items: chips, limit: 8) }
        }
        .padding(14)
        .frame(width: 300, alignment: .leading)
        .foregroundStyle(P.text).modifier(APopoverChrome())
    }
}

struct UnitDetailsButton: View {
    @Environment(AirshipStore.self) private var store
    let host: String
    let unit: Unit
    @State private var open = false
    var body: some View {
        let id = RowID.unit(host: host, name: unit.displayName)
        Button { open.toggle() } label: { Image(systemName: "info.circle").font(.appSystem(size: 14, weight: .regular)) }
            .help(Shortcuts.help("Details", .details).replacingOccurrences(of: "Space", with: "⌘I"))
            .popover(isPresented: $open, arrowEdge: .bottom) { PanelUnitDetails(host: host, unit: unit) }
            .onChange(of: ShellState.shared.detailsRequest) { _, r in if r == id { ShellState.shared.detailsRequest = nil; open = true } }
            .onChange(of: open) { _, o in if KeyRouter.debug { NSLog("Airship keys: details %@ %@", id.key, o ? "open" : "closed") } }
    }
}

struct PaneSidebarRow: View {
    @Environment(AirshipStore.self) private var store
    let host: String
    let pane: OtherPane
    var childCount = 0
    @State private var details = false

    private var key: String { RowID.pane(host: host, ref: pane.paneRef).key }
    private var canMove: Bool { pane.runtime != nil }

    var body: some View {
        Label {
            HStack(spacing: 6) {
                Text(pane.title).lineLimit(1).truncationMode(.middle)
                    .frame(minWidth: 0, maxWidth: .infinity, alignment: .leading)
                Spacer(minLength: 4)
                Text(pane.statusLabel).font(.appSystem(size: 11)).foregroundStyle(pane.blocked != nil || pane.activity == "needs_you" || pane.activity == "asked" ? P.warnFg : P.text3).lineLimit(1).layoutPriority(1)
            }
        } icon: {
            StatusGlyph(info: ActivityInfo(pane.activity, reason: pane.activity_reason, since: pane.activity_since, runtime: pane.runtime, staleNote: store.isStale(host) ? "Host not reporting" : nil))
        }
        .help([pane.statusLabel, pane.activity_reason, pane.command, pane.cwd, pane.last_line, pane.adoptable?.reason].compactMap { $0 }.joined(separator: "\n"))
        .contextMenu {
            PanelMenuItems(items: menu)
            if store.movesEnabled { Menu("Move To") { PanelMenuItems(items: moveItems) }.disabled(!canMove || store.hosts.count < 2) }
            PanelMenuItems(items: [AMenuItem("Details", separatorBefore: true) { details = true }])
        }
        .popover(isPresented: $details, arrowEdge: .trailing) { detailsBody }
        .onChange(of: ShellState.shared.detailsRequest) { _, value in
            if value?.key == key { ShellState.shared.detailsRequest = nil; details = true }
        }
    }

    private var menu: [AMenuItem] {
        [AMenuItem("Attach") { ShellState.shared.activate(key, store, focusTerminal: true) },
         AMenuItem("Adopt", disabledReason: pane.adoptable?.in_place == true ? nil : (pane.adoptable?.reason ?? "Not adoptable in place")) { store.perform(["adopt", pane.paneRef, "--in-place"], host: host) },
         AMenuItem("Adopt as Orchestrator…", disabledReason: pane.adoptable?.reparent == true ? nil : (pane.adoptable?.reason ?? "Not adoptable")) { store.sheet = .adopt(host, pane) }]
    }
    private var moveItems: [AMenuItem] {
        store.hosts.filter { $0 != host }.map { h in AMenuItem(store.label(h), id: h) { store.sheet = .move(PendingMove(source: MoveSource(host: host, name: pane.paneRef), to: h)) } }
    }
    private var detailsBody: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text(pane.title).font(AType.heading.font)
            Text(ActivityInfo(pane.activity, reason: pane.activity_reason, since: pane.activity_since, runtime: pane.runtime).tooltip).font(AType.small.font).foregroundStyle(P.text2)
            if let c = pane.command { Text(c).font(AType.caption.font.monospaced()).lineLimit(2) }
            if let cwd = pane.cwd { Text(cwd).font(AType.caption.font.monospaced()).foregroundStyle(P.text2).lineLimit(1).truncationMode(.middle) }
            Text(pane.paneRef).font(AType.caption.font.monospaced()).foregroundStyle(P.text2)
            if let reason = pane.adoptable?.reason { Text(reason).font(AType.caption.font).foregroundStyle(P.text2) }
        }
        .padding(14)
        .frame(width: 300, alignment: .leading)
        .foregroundStyle(P.text).modifier(APopoverChrome())
    }
}

@MainActor enum NewMenu {
    static func items(_ store: AirshipStore) -> [AMenuItem] {
        [AMenuItem("New thread…", key: Shortcuts.key(.new)) { store.beginNew() },
         AMenuItem("Start as lane…") { store.beginNew(lane: true) },
         AMenuItem("Add Machine…", key: Shortcuts.key(.addHost), separatorBefore: true) { store.sheet = .addHost }]
    }
}

struct SidebarFilter: View {
    @Binding var text: String
    var focused: FocusState<Bool>.Binding
    @Environment(\.aIncreasedContrast) private var increasedContrast
    @State private var hover = false

    var body: some View {
        HStack(spacing: 6) {
            GlyphView(glyph: .search, size: .sm, color: P.text3)
            TextField("", text: $text)
                .textFieldStyle(.plain)
                .font(.appSystem(size: 13))
                .foregroundStyle(P.text)
                .overlay(alignment: .leading) {
                    if text.isEmpty {
                        Text("Filter").font(.appSystem(size: 13)).foregroundStyle(P.text3)
                            .allowsHitTesting(false).accessibilityHidden(true)
                    }
                }
                .accessibilityLabel("Filter")
                .focused(focused)
                .onExitCommand { if text.isEmpty { focused.wrappedValue = false } else { text = "" } }
            if !text.isEmpty {
                Button { text = "" } label: {
                    Image(systemName: "xmark.circle.fill").font(.appSystem(size: 11)).foregroundStyle(P.text3)
                }
                .buttonStyle(.plain).help("Clear")
            }
        }
        .padding(.horizontal, 8)
        .frame(height: Space.scaled(28))
        .background(hover || focused.wrappedValue ? P.hover : P.inset, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
        .overlay {
            RoundedRectangle(cornerRadius: 7, style: .continuous)
                .strokeBorder(focused.wrappedValue ? P.accent.opacity(0.7) : increasedContrast ? P.borderStrong : P.border,
                              lineWidth: focused.wrappedValue || increasedContrast ? 1 : 0.5)
        }
        .contentShape(Rectangle())
        .onTapGesture { focused.wrappedValue = true }
        .onHover { hover = $0 }
        .accessibilityElement(children: .contain)
        .accessibilityLabel("Filter")
    }
}
