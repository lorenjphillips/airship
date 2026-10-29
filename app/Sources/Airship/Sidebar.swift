import SwiftUI
import AppKit

// MARK: Sidebar (app.md §3, system.md §6.1)

/// The window's source list: Needs You, Moves and History, then one collapsible section per host with its
/// units (lanes nested under the orchestrator that started them) and its other panes. Selecting a row drives
/// the detail: a unit or pane opens its terminal, a page shows that page.
struct SidebarView: View {
    @Environment(AirshipStore.self) private var store
    @State private var shell = ShellState.shared
    @State private var listID = UUID()
    var filterFocus: FocusState<Bool>.Binding

    var body: some View {
        // A source list must take the split column's proposal, rather than letting
        // a search field or a long row impose its intrinsic minimum on the column.
        GeometryReader { geometry in
            sourceList.frame(width: geometry.size.width, height: geometry.size.height, alignment: .topLeading)
        }
    }

    private var sourceList: some View {
        let order = SidebarTree.order(store)
        let hosts = store.hosts.filter { !store.filterActive || store.hostMatchesFilter($0) }
        return ScrollViewReader { proxy in
            List(selection: Binding<String?>(get: { shell.shownKey(store) }, set: { shell.activate($0, store) })) {
                Group {
                    pageRow(.needsYou, count: NeedsYou.items(store).count).padding(.top, 8).tourAnchor(.sidebar)
                    pageRow(.moves, count: PanelNav.moveCount(store))
                    pageRow(.history, count: store.frames.values.reduce(0) { $0 + ($1.history?.count ?? 0) })
                }
                if store.hosts.isEmpty {
                    Text("No machines yet").font(.appSystem(size: 11)).foregroundStyle(P.text2)
                        .listRowInsets(EdgeInsets(top: 12, leading: 0, bottom: 0, trailing: 0))
                }
                ForEach(hosts, id: \.self) { SidebarHostSection(host: $0) }
                if store.filterActive, hosts.isEmpty, !store.hosts.isEmpty {
                    Text("No matches for “\(shell.filterText)”").foregroundStyle(P.text2)
                }
            }
            .listStyle(.sidebar)
            .buttonStyle(.plain)
            .environment(\.defaultMinListRowHeight, Space.rowH1)
            .scrollContentBackground(.hidden)
            .contentMargins(.horizontal, 0, for: .scrollContent)
            .contentMargins(.top, Space.x8, for: .scrollContent)
            .modifier(ASidebarBackground())
            .background(AListChrome())
            .onAppear {
                shell.panel.scrollers[listID] = { key in DispatchQueue.main.async { withAnimation(Motion.reduced ? nil : Motion.panel) { proxy.scrollTo(key) } } }
                shell.panel.order = order
            }
            .onDisappear { shell.panel.scrollers[listID] = nil }
            .onChange(of: order) { _, o in shell.panel.order = o }
        }
        .safeAreaInset(edge: .top, spacing: 0) {
            SidebarFilter(text: $shell.filterText, focused: filterFocus)
                .padding(.horizontal, 16).padding(.bottom, 4)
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
            ACount(count: count, tone: page != .history && count > 0 ? .warn : .neutral)
        }
        .modifier(ASidebarRow(selected: shell.shownKey(store) == RowID.page(page).key))
        .tag(RowID.page(page).key)
        .id(RowID.page(page).key)
    }

    /// Shown while the status feed is down; rows keep their last state (app.md §2.2).
    private var reconnecting: some View {
        HStack(spacing: 6) {
            ProgressView().controlSize(.small)
            Text("Reconnecting…").font(AType.small.font).foregroundStyle(P.text2).lineLimit(1)
            Spacer(minLength: 0)
        }
        .padding(.horizontal, 16).padding(.vertical, 10)
        .help("The status feed is restarting · rows show their last state")
    }
}

// MARK: Order

/// One unit in the sidebar and the units it started (`parent`), shown nested under it.
struct SidebarNode: Identifiable {
    let unit: Unit
    var children: [Unit]
    var id: String { unit.displayName }
}

@MainActor enum SidebarTree {
    static let roles = ["orchestrator", "lane", "agent"]

    /// A host's units in sidebar order: each orchestrator followed by the units it started, then the remaining
    /// lanes and agents, each group by name. While the search holds text the tree flattens to the matches.
    static func nodes(_ host: String, _ s: AirshipStore) -> [SidebarNode] {
        let units = (s.frames[host]?.units ?? []).filter { roles.contains($0.roleName) }
        if s.filterActive { return byRole(units.filter { s.matchesFilter($0.displayName) }).map { SidebarNode(unit: $0, children: []) } }
        let orchestrators = units.filter { $0.roleName == "orchestrator" }.sorted { $0.displayName < $1.displayName }
        let names = Set(orchestrators.map(\.displayName))
        func parent(_ u: Unit) -> String? { u.roleName == "orchestrator" ? nil : u.parent.flatMap { names.contains($0) ? $0 : nil } }
        var nodes = orchestrators.map { o in SidebarNode(unit: o, children: byRole(units.filter { parent($0) == o.displayName })) }
        nodes += byRole(units.filter { $0.roleName != "orchestrator" && parent($0) == nil }).map { SidebarNode(unit: $0, children: []) }
        return nodes
    }

    static func disclose(_ expanded: Bool, _ s: AirshipStore) -> Bool {
        let shell = ShellState.shared
        switch shell.selection {
        case .host(let host)?:
            if expanded { shell.collapsedHosts.remove(host) } else { shell.collapsedHosts.insert(host) }
            return true
        case .unit(let host, let name)?:
            if let node = nodes(host, s).first(where: { $0.unit.displayName == name }), !node.children.isEmpty {
                let key = host + ":" + name
                if expanded { shell.collapsedParents.remove(key) } else { shell.collapsedParents.insert(key) }
                return true
            }
            if !expanded, let parent = nodes(host, s).first(where: { $0.children.contains { $0.displayName == name } }) {
                shell.activate(RowID.unit(host: host, name: parent.unit.displayName).key, s, focusTerminal: false)
                return true
            }
        case .pane(let host, _)?:
            if expanded { shell.openPanes.insert(host) } else { shell.openPanes.remove(host) }
            return true
        default: break
        }
        return false
    }

    static func byRole(_ units: [Unit]) -> [Unit] {
        roles.flatMap { r in units.filter { $0.roleName == r }.sorted { $0.displayName < $1.displayName } }
    }

    /// Units in visual order across hosts, as the rows show them (collapsed sections and parents hide theirs).
    static func visibleUnits(_ s: AirshipStore) -> [(String, Unit)] {
        let shell = ShellState.shared
        return s.hosts.flatMap { host -> [(String, Unit)] in
            guard !shell.collapsedHosts.contains(host) else { return [] }
            return nodes(host, s).flatMap { n in
                [(host, n.unit)] + (shell.collapsedParents.contains(host + ":" + n.unit.displayName) ? [] : n.children.map { (host, $0) })
            }
        }
    }

    /// Every unit and pane row in visual order (`RowID.key` strings), for ↑ ↓ through the selection.
    static func order(_ s: AirshipStore) -> [String] {
        let shell = ShellState.shared
        return s.hosts.flatMap { host -> [String] in
            guard !shell.collapsedHosts.contains(host) || s.filterActive else { return [] }
            let units = nodes(host, s).flatMap { node in
                [node.unit] + (shell.collapsedParents.contains(host + ":" + node.unit.displayName) && !s.filterActive ? [] : node.children)
            }
            var keys = units.map { RowID.unit(host: host, name: $0.displayName).key }
            if shell.openPanes.contains(host) || s.filterActive {
                keys += (s.frames[host]?.other ?? []).filter { s.matchesFilter($0.title) }.map { RowID.pane(host: host, ref: $0.paneRef).key }
            }
            return keys
        }
    }
}

// MARK: Host section

/// One host: its header (label and permission mode, the host menu), notices (not reporting, framework
/// unavailable, drop state), its units, arriving moves and the collapsed "Other Terminals" group.
struct SidebarHostSection: View {
    @Environment(AirshipStore.self) private var store
    let host: String

    var body: some View {
        let shell = ShellState.shared
        let status = store.frames[host]
        Group {
            SidebarHostHeader(host: host)
                .padding(.top, 12)
                .listRowInsets(EdgeInsets(top: 0, leading: 0, bottom: 0, trailing: 0))
                .listRowBackground(Color.clear)
            if !shell.collapsedHosts.contains(host) || store.filterActive {
            notices(status)
            if status == nil {
                HStack(spacing: 6) { ProgressView().controlSize(.small); Text("Loading…").foregroundStyle(P.text2) }
            } else {
                ForEach(SidebarTree.nodes(host, store)) { node in
                    if node.children.isEmpty {
                        unitRow(node.unit)
                    } else {
                        let key = host + ":" + node.unit.displayName
                        unitRow(node.unit)
                            .overlay(alignment: .trailing) {
                                SidebarDisclosure(open: !shell.collapsedParents.contains(key), label: node.unit.displayName) {
                                    if !shell.collapsedParents.insert(key).inserted { shell.collapsedParents.remove(key) }
                                }.padding(.trailing, 36)
                            }
                            .onKeyPress(.leftArrow) { shell.collapsedParents.insert(key); return .handled }
                            .onKeyPress(.rightArrow) { shell.collapsedParents.remove(key); return .handled }
                        if !shell.collapsedParents.contains(key) || store.filterActive {
                            ForEach(node.children, id: \.displayName) { unitRow($0, child: true) }
                        }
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
                    .help("Arriving from \(move.from ?? "another host") · \(MovePhase.label(move.phase))")
                }
                // One empty state speaks for every empty host (the detail's); "No units" marks an empty host among busy ones.
                if (status?.units ?? []).isEmpty, (status?.other ?? []).isEmpty, !store.allHostsEmpty, !store.filterActive {
                    Text("No units").foregroundStyle(P.text2)
                }
                panes(status)
            }
            }
        }
    }

    private func unitRow(_ unit: Unit, child: Bool = false) -> some View {
        let key = RowID.unit(host: host, name: unit.displayName).key
        return UnitSidebarRow(host: host, unit: unit)
            .padding(.leading, child ? 16 : 0)
            .modifier(ASidebarRow(selected: ShellState.shared.shownKey(store) == key)).tag(key).id(key)
    }

    private func arriving(_ status: HostStatus?) -> [MoveRecord] {
        (status?.moves ?? []).filter { $0.to == host && !$0.isTerminal && $0.state != "done" && store.matchesFilter(any: [$0.unit, $0.from, $0.to]) }
    }

    @ViewBuilder private func notices(_ status: HostStatus?) -> some View {
        // While the whole feed is down the sidebar's Reconnecting line speaks for every host.
        if store.feedUp, store.isStale(host), status != nil {
            TimelineView(.periodic(from: .now, by: 5)) { c in
                Label("Not reporting · \(Fmt.elapsed(since: store.lastSeen[host]?.timeIntervalSince1970, now: c.date))", systemImage: "exclamationmark.triangle")
                    .foregroundStyle(P.warnFg).lineLimit(1)
            }
            .help("No frame from \(store.label(host)) for two intervals · rows show their last state")
        }
        if let error = status?.error, status?.reachable == false {
            Text(error.message ?? "Host error").font(AType.small.font).foregroundStyle(P.text2).lineLimit(2)
        }
        if let f = status?.framework, let code = ["framework_missing", "framework_incompatible"].first(where: { f.warningCodes.contains($0) }) {
            Label("Framework unavailable", systemImage: "puzzlepiece.extension")
                .foregroundStyle(P.text2)
                .help((f.warningMessage(code) ?? "The framework was not found on \(store.label(host)), so lane roles are off until it is installed or compatible") + " · Settings › Defaults")
                .contextMenu { PanelMenuItems(items: [AMenuItem("Framework Settings…") { store.settingsTab = "Defaults"; store.settingsOverridesOpen = true; store.settingsOpen = true }]) }
        }
        if let source = store.drag, source.host != host { dropState }
    }

    /// While a unit is dragged: what dropping it here would do (the move preflight's verdict for this host).
    @ViewBuilder private var dropState: some View {
        if let c = store.dropChecks[host] {
            if c.verdict == "fail" {
                Label(c.headline ?? c.checks?.first { $0.grade == "fail" }?.heading ?? "Cannot move here", systemImage: "xmark.circle").foregroundStyle(P.badFg).lineLimit(1)
            } else if c.verdict == "wait" {
                Label("Waits: \(c.headline ?? "idle")", systemImage: "clock").foregroundStyle(P.warnFg).lineLimit(1)
            } else {
                let n = (c.checks ?? []).filter { $0.grade == "warn" }.count
                Label(n > 0 ? "Drop to move · \(n) \(n == 1 ? "warning" : "warnings")" : "Drop to move", systemImage: "arrow.down.to.line")
                    .foregroundStyle(n > 0 ? P.warnFg : P.accent).lineLimit(1)
            }
        } else {
            HStack(spacing: 6) { ProgressView().controlSize(.small); Text("Checking…").foregroundStyle(P.text2) }
        }
    }

    @ViewBuilder private func panes(_ status: HostStatus?) -> some View {
        let shell = ShellState.shared
        let panes = (status?.other ?? []).filter { store.matchesFilter($0.title) }
        if !panes.isEmpty {
            let truncated = status?.truncated == true || status?.tmux?.truncated == true
            Button {
                if !shell.openPanes.insert(host).inserted { shell.openPanes.remove(host) }
            } label: {
            HStack(spacing: 8) {
                Text("Other Terminals").foregroundStyle(P.text2).lineLimit(1).truncationMode(.tail)
                Spacer(minLength: 4)
                Image(systemName: "chevron.right").font(.appSystem(size: 9, weight: .medium))
                    .rotationEffect(.degrees(shell.openPanes.contains(host) ? 90 : 0)).foregroundStyle(P.text3)
                    .frame(width: 20, height: Space.scaled(24))
                ACount(count: panes.count, suffix: truncated ? "+" : "")
            }
            }
            .buttonStyle(.plain)
            .modifier(ASidebarRow(selected: false))
            .selectionDisabled()
            .help("Terminal sessions on \(store.label(host)) outside Airship. Select a row to attach.")
            if shell.openPanes.contains(host) || store.filterActive {
                ForEach(panes, id: \.paneRef) { pane in
                    let key = RowID.pane(host: host, ref: pane.paneRef).key
                    PaneSidebarRow(host: host, pane: pane)
                        .padding(.leading, 16)
                        .modifier(ASidebarRow(selected: shell.shownKey(store) == key)).tag(key).id(key)
                        .onTapGesture { shell.activate(key, store, focusTerminal: true) }
                }
            }
        }
    }
}

/// The host header: its label plus a nondefault permission mode (amber for Full Access).
/// Default policy remains in help and the Permissions sheet. Right-click for the host menu; drop a unit on it to move the unit here.
struct SidebarHostHeader: View {
    @Environment(AirshipStore.self) private var store
    let host: String

    var body: some View {
        let label = store.label(host)
        let stale = store.isStale(host)
        HStack(spacing: 6) {
            Text(label).font(.appSystem(size: 11, weight: .semibold)).foregroundStyle(P.text2).lineLimit(1).truncationMode(.tail).layoutPriority(1)
            HostModeIndicator(mode: store.permissions(host)?.mode, note: staleNote).layoutPriority(2)
            Spacer(minLength: 0)
            SidebarDisclosure(open: !ShellState.shared.collapsedHosts.contains(host), label: label) {
                if !ShellState.shared.collapsedHosts.insert(host).inserted { ShellState.shared.collapsedHosts.remove(host) }
            }
        }
        .textCase(nil).frame(minHeight: Space.scaled(28))
        .opacity(stale ? 0.7 : 1)
        .help(tooltip)
        .contentShape(Rectangle())
        .contextMenu { PanelMenuItems(items: HostMenu.items(host, store)) }
        .dropDestination(for: String.self) { items, _ in
            guard let text = items.first, let source = MoveSource.decode(text) else { return false }
            store.drop(source, to: host); return true
        }
        .accessibilityElement(children: .combine)
        .accessibilityLabel("\(label), \(PermissionMark.label(store.permissions(host)?.mode))")
    }

    private var tooltip: String {
        let status = store.frames[host]
        var lines = [store.label(host) + (store.label(host) != host ? " (\(host))" : "") + (store.inventory.first { $0.id == host }?.isLocal == true ? " · this Mac" : "")]
        lines.append("Permissions: \(PermissionMark.label(store.permissions(host)?.mode))")
        if let free = status?.metrics?.memoryFreePercent { lines.append("\(Int(free.rounded()))% memory free") }
        if let c = status?.capacity, let slots = c.slots {
            lines.append("\(c.used ?? 0) of \(slots) slots" + ((c.heavy_slots ?? 0) > 0 ? " · heavy \(c.heavy_used ?? 0) of \(c.heavy_slots ?? 0)" : ""))
        }
        if store.isStale(host) { lines.append("Not reporting") }
        return lines.joined(separator: "\n")
    }

    private var staleNote: String? {
        let p = store.permissions(host)
        if p?.policy_stale == true { return "\(host) hasn't received the change yet (unreachable)" }
        if let d = p?.degraded, !d.isEmpty { return d.map { "\($0.key): \($0.value)" }.sorted().joined(separator: "\n") }
        return nil
    }
}

/// Nondefault host policy as quiet text; Full Access is amber. Default policy is omitted, with a small
/// warning dot only when a pending or degraded policy needs attention.
struct HostModeIndicator: View {
    let mode: String?
    var note: String? = nil

    var body: some View {
        if mode == "auto" || mode == "unattended" {
            Text(PermissionMark.label(mode))
                .font(.appSystem(size: 11, weight: .regular))
                .foregroundStyle(mode == "unattended" || note != nil ? P.warnFg : P.text3)
                .lineLimit(1).fixedSize()
                .help(note ?? "Permissions: \(PermissionMark.label(mode))")
        } else if let note {
            ADot(color: P.warnDot, size: 4).help(note)
        }
    }
}

/// The host menu (header right-click, the Host menu bar menu shares the actions).
@MainActor enum HostMenu {
    static func items(_ host: String, _ store: AirshipStore) -> [AMenuItem] {
        [AMenuItem("Permissions…", key: Shortcuts.key(.permissions)) { store.sheet = .permissions(host) },
         AMenuItem("Defaults…", key: Shortcuts.key(.hostModels)) { store.settingsModelHost = host; store.settingsTab = "Defaults"; store.settingsOpen = true },
         AMenuItem("Doctor", key: Shortcuts.key(.doctor)) { Task { let e = await store.action(["doctor"], host: host); store.sheet = .checks(e.data(as: CheckReport.self)?.checks ?? []) } },
         AMenuItem("Reap Finished Lanes", key: Shortcuts.key(.reap)) { store.perform(["reap"], host: host) },
         AMenuItem("Evacuate…", key: Shortcuts.key(.evacuate), separatorBefore: true) { store.sheet = .evacuate(host) },
         AMenuItem("Remove Host…", destructive: true, disabledReason: store.inventory.first(where: { $0.id == host })?.isLocal == true ? "This Mac cannot be removed" : nil) { store.sheet = .removeHost(host) }]
    }
}

// MARK: Unit row

/// A unit on one line: its status mark, its name, and on the right either how many things it is waiting on you
/// for, or how long it has been in its state. Everything else (reason, runtime, model, framework chips, move
/// state) is in the tooltip and the Details popover (⌘I).
struct UnitSidebarRow: View {
    @Environment(AirshipStore.self) private var store
    let host: String
    let unit: Unit
    @State private var details = false

    private var rowID: RowID { .unit(host: host, name: unit.displayName) }
    private var source: MoveSource { MoveSource(host: host, name: unit.displayName) }

    var body: some View {
        let stale = store.isStale(host)
        let index = store.showNumbers ? SidebarTree.visibleUnits(store).firstIndex { $0.0 == host && $0.1.displayName == unit.displayName } : nil
        HStack(spacing: 8) {
            StatusGlyph(info: ActivityInfo(unit.activity, reason: unit.reason, since: unit.since, runtime: unit.runtime, staleNote: stale ? "Host not reporting" : nil))
            HStack(spacing: 6) {
                Text(unit.displayName).font(.appSystem(size: 13, weight: .regular)).lineLimit(1).truncationMode(.tail)
                    .frame(minWidth: 0, maxWidth: .infinity, alignment: .leading)
                    .foregroundStyle(stale ? AnyShapeStyle(P.text2) : AnyShapeStyle(P.text))
                Spacer(minLength: 24)
                if let index, index < 9 {
                    Text("⌘\(index + 1)").font(.appSystem(size: 11)).foregroundStyle(P.text2)
                } else if attention > 0 {
                    AttentionBadge(count: attention)
                } else if let age {
                    Text(age).font(.appSystem(size: 11, design: .monospaced)).foregroundStyle(P.text3).frame(width: Space.scaled(28), alignment: .trailing)
                }
            }
        }
        .opacity(unit.activity == "moving" || store.drag == source ? 0.55 : 1)
        .help(tooltip)
        .contextMenu {
            PanelMenuItems(items: menuHead)
            Menu("Move To") { PanelMenuItems(items: moveItems) }.disabled(!unit.isDraggable || store.hosts.count < 2)
            PanelMenuItems(items: menuTail)
        }
        .popover(isPresented: $details, arrowEdge: .trailing) { PanelUnitDetails(host: host, unit: unit) }
        // The toolbar's Details answers for the unit whose terminal is open; the row for any other.
        .onChange(of: ShellState.shared.detailsRequest) { _, r in
            if r == rowID, !isOpen { ShellState.shared.detailsRequest = nil; details = true }
        }
        .onChange(of: details) { _, open in if KeyRouter.debug { NSLog("Airship keys: details %@ %@", rowID.key, open ? "open" : "closed") } }
        .onDrag {
            guard unit.isDraggable else { return NSItemProvider() }
            store.beginDrag(source); return NSItemProvider(object: source.payload as NSString)
        }
        .dropDestination(for: String.self) { items, _ in
            guard let text = items.first, let s = MoveSource.decode(text), s.host != host else { return false }
            store.drop(s, to: host); return true
        }
    }

    private var isOpen: Bool { store.terminal?.host == host && store.terminal?.target == unit.displayName }

    /// Open decisions this unit asked plus its own blocking dialog.
    private var attention: Int {
        let decisions = (store.frames[host]?.decisions ?? []).filter { ($0.status == nil || $0.status == "open") && $0.asker?.unit == unit.displayName }.count
        return decisions + (unit.blocked != nil ? 1 : 0)
    }
    private var age: String? {
        guard let since = unit.since, ["working", "idle", "asked", "starting", "refreshing"].contains(unit.activity ?? "") else { return nil }
        let s = Fmt.elapsed(since: since)
        return s.isEmpty ? nil : s
    }

    /// Activity and reason, runtime · model · effort · context, then every chip the row no longer draws.
    private var tooltip: String {
        let specs = [unit.runtime.map { $0 == "codex" ? "Codex" : $0 == "claude" ? "Claude" : $0 }, unit.model, unit.effort,
                     unit.ctx_limit.map { l in (unit.ctx_tokens.map { "\(Fmt.tokens($0)) of " } ?? "") + "\(Fmt.tokens(l)) context" }].compactMap { $0 }
        var lines = [ActivityInfo(unit.activity, reason: unit.reason, since: unit.since, runtime: nil).tooltip.components(separatedBy: "\n").first ?? ""]
        if let message = unit.last_message, unit.reason == nil { lines.append(message) }
        if !specs.isEmpty { lines.append(specs.joined(separator: " · ")) }
        lines.append(contentsOf: UnitChips.items(unit).map(\.text))
        lines.append(KeyCap.help("Details", Shortcuts.find(.details).menuEquivalent?.description))
        return lines.joined(separator: "\n")
    }

    private var menuHead: [AMenuItem] {
        var items = [AMenuItem("Open Terminal", key: Shortcuts.find(.openTerminal).menuEquivalent?.description) { ShellState.shared.activate(rowID.key, store, focusTerminal: true) },
                     AMenuItem(Shortcuts.find(.openShell).title) { store.openShell(host, unit.displayName) },
                     AMenuItem("Send Message…", key: Shortcuts.key(.sendMessage)) { store.sheet = .send(host, unit) },
                     AMenuItem("Details", key: Shortcuts.find(.details).menuEquivalent?.description) { details = true },
                     AMenuItem("Model & Context…", key: Shortcuts.key(.modelContext)) { store.sheet = .models(host, unit) }]
        if unit.caps?.refresh == true {
            items.append(AMenuItem("Refresh Context", key: Shortcuts.key(.refreshContext)) { store.perform(["refresh", unit.displayName], host: host) })
            items.append(AMenuItem("Auto Nudges", key: Shortcuts.key(.autoNudges), checked: unit.auto == true) { store.perform(["auto", unit.displayName, unit.auto == true ? "off" : "on"], host: host) })
        }
        items.append(AMenuItem("Restart", key: Shortcuts.key(.restart), separatorBefore: true) { store.perform(["restart", unit.displayName], host: host) })
        items.append(AMenuItem("Rename…", key: Shortcuts.key(.rename)) { store.sheet = .rename(host, unit) })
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

/// Immediate, reversible unit actions shared by buttons, menus, the palette and keyboard.
@MainActor enum UnitActions {
    static func stop(_ host: String, _ unit: Unit, _ s: AirshipStore) {
        Task { await run(host, unit, s, closing: false) }
    }
    static func close(_ host: String, _ unit: Unit, _ s: AirshipStore) {
        Task { await run(host, unit, s, closing: true) }
    }
    static func run(_ host: String, _ unit: Unit, _ s: AirshipStore, closing: Bool) async {
        // Mock actions only reach the injected runner; never construct a live CLI here.
        let name = unit.displayName
        let result = await s.action([closing ? "close" : "stop", name], host: host, silent: true)
        guard result.succeeded else { return }
        let undoArgs: [String]
        if closing {
            if s.terminal?.host == host && s.terminal?.target == name { s.closeTerminal() }
            guard let id = result.data?["history"]?["id"]?.string else {
                s.setToast(Toast(message: "Closed \(name) to History", hint: "Open History to resume this session", error: false))
                return
            }
            undoArgs = ["history", "resume", id]
        } else {
            undoArgs = ["restart", name]
        }
        s.setToast(Toast(message: closing ? "Closed \(name) to History" : "Stopped \(name)",
                         hint: closing ? "History → Resume brings it back" : "Unit kept · Restart resumes it",
                         error: false, undo: {
            Task {
                let restored = await s.action(undoArgs, host: host)
                if restored.succeeded, closing { s.openTerminal(host, name) }
            }
        }, undoLabel: closing ? "Bring back" : "Restart", undoTakesFocus: true), duration: 30)
    }
}

/// How many things a unit waits on you for: a small orange count (orange is attention, §1.3).
struct AttentionBadge: View {
    let count: Int
    var body: some View {
        ACount(count: count, tone: .warn)
            .help(count == 1 ? "1 thing needs you" : "\(count) things need you")
            .accessibilityLabel(count == 1 ? "1 thing needs you" : "\(count) things need you")
    }
}

/// The chips a unit carries (app.md §6.1), as text and tone, for tooltips and the Details popover.
@MainActor enum UnitChips {
    static func items(_ unit: Unit) -> [AChipRow.Item] {
        var items = (unit.framework?.chips ?? []).compactMap { c in c.text.map { AChipRow.Item($0, tone: Tone(c.tone), hint: c.hint, url: c.url.flatMap(URL.init(string:))) } }
        if unit.permissions?.matches_host == false {
            let text = unit.permissions?.exceeds_host == true ? "exceeds host" : unit.permissions?.degraded != nil ? "degraded" : "\(PermissionMark.label(unit.permissions?.mode).lowercased()) · restarts at idle"
            items.append(.init(text, tone: .warn, hint: "The host's permission mode changed; this unit picks it up at its next restart"))
        }
        if unit.hasPending { items.append(.init("model change at idle", tone: .info, hint: "A model or context change applies at the next idle point")) }
        if let warning = unit.model_warning { items.append(.init(warning, tone: .warn)) }
        if let move = unit.move {
            let text = "\(move.role == "dest" ? "from" : "→") \(move.peer ?? "") · \(MovePhase.label(move.phase))"
            items.append(.init(text, tone: move.state == "frozen" ? .bad : .warn, hint: move.error ?? move.hint ?? "Move \(move.id ?? "") · \(MovePhase.label(move.phase))"))
        }
        if let from = unit.moved_from, Date().timeIntervalSince1970 - (unit.moved_at ?? 0) < 600 { items.append(.init("from \(from)", hint: "Arrived here \(Fmt.elapsed(since: unit.moved_at)) ago")) }
        for note in unit.move_notes ?? [] { items.append(.init(note, tone: .info)) }
        return items
    }
}

/// The unit details popover (⌘I, Details in the menus and the toolbar): activity, runtime · model · effort ·
/// context, session id (click copies), started, folder, and every chip.
struct PanelUnitDetails: View {
    @Environment(AirshipStore.self) var store
    let host: String
    let unit: Unit
    @State private var copied = false
    var body: some View {
        let info = ActivityInfo(unit.activity, reason: unit.reason, since: unit.since, runtime: unit.runtime)
        VStack(alignment: .leading, spacing: 8) {
            Text(unit.displayName).font(AType.heading.font)
            Text(info.tooltip).font(AType.small.font).foregroundStyle(P.text2).fixedSize(horizontal: false, vertical: true)
            let specs = [unit.runtime.map { $0 == "codex" ? "Codex" : $0 == "claude" ? "Claude" : $0 }, unit.model, unit.effort, unit.ctx_limit.map { l in (unit.ctx_tokens.map { "\(Fmt.tokens($0)) of " } ?? "") + Fmt.tokens(l) }].compactMap { $0 }
            if !specs.isEmpty { Text(specs.joined(separator: " · ")).font(AType.small.font).lineLimit(2) }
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
            let chips = UnitChips.items(unit)
            if !chips.isEmpty { AChipRow(items: chips, limit: 8) }
        }
        .padding(14)
        .frame(width: 300, alignment: .leading)
        .foregroundStyle(P.text).modifier(APopoverChrome())
    }
}

/// The toolbar's Details (ⓘ, ⌘I) for the unit whose terminal is open: the same popover as the row's.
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

// MARK: Pane row

/// A tmux pane Airship does not manage, on one line: mark, title, activity. Selecting it attaches; the
/// menu adopts it (in place, or as an orchestrator) or moves it.
struct PaneSidebarRow: View {
    @Environment(AirshipStore.self) private var store
    let host: String
    let pane: OtherPane
    @State private var details = false

    private var key: String { RowID.pane(host: host, ref: pane.paneRef).key }
    private var canMove: Bool { pane.runtime != nil }

    var body: some View {
        Label {
            HStack(spacing: 6) {
                Text(pane.title).lineLimit(1).truncationMode(.tail)
                    .frame(minWidth: 0, maxWidth: .infinity, alignment: .leading)
                Spacer(minLength: 4)
                Text(pane.statusLabel).font(.appSystem(size: 11)).foregroundStyle(pane.blocked != nil || pane.activity == "needs_you" || pane.activity == "asked" ? P.warnFg : P.text2).lineLimit(1)
            }
        } icon: {
            StatusGlyph(info: ActivityInfo(pane.activity, reason: pane.activity_reason, since: pane.activity_since, runtime: pane.runtime, staleNote: store.isStale(host) ? "Host not reporting" : nil))
        }
        .help([pane.statusLabel, pane.activity_reason, pane.command, pane.cwd, pane.last_line, pane.adoptable?.reason].compactMap { $0 }.joined(separator: "\n"))
        .contextMenu {
            PanelMenuItems(items: menu)
            Menu("Move To") { PanelMenuItems(items: moveItems) }.disabled(!canMove || store.hosts.count < 2)
            PanelMenuItems(items: [AMenuItem("Details", separatorBefore: true) { details = true }])
        }
        .popover(isPresented: $details, arrowEdge: .trailing) { detailsBody }
        .onChange(of: ShellState.shared.detailsRequest) { _, value in
            if value?.key == key { ShellState.shared.detailsRequest = nil; details = true }
        }
        .onDrag {
            guard canMove else { return NSItemProvider() }
            let source = MoveSource(host: host, name: pane.paneRef); store.beginDrag(source); return NSItemProvider(object: source.payload as NSString)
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

// MARK: New

/// The kinds of unit (and a machine) the toolbar's New menu, the File menu and the empty state create.
@MainActor enum NewMenu {
    static func items(_ store: AirshipStore) -> [AMenuItem] {
        [AMenuItem("Orchestrator…", key: Shortcuts.key(.newOrchestrator)) { store.beginNew("orchestrator") },
         AMenuItem("Lane…", key: Shortcuts.key(.newLane)) { store.beginNew("lane") },
         AMenuItem("Agent…", key: Shortcuts.key(.newAgent)) { store.beginNew("agent") },
         AMenuItem("Add Machine…", key: Shortcuts.key(.addHost), separatorBefore: true) { store.sheet = .addHost }]
    }
}

/// Trailing disclosure occupies a fixed slot and never changes the leading text edge.
struct SidebarDisclosure: View {
    let open: Bool
    let label: String
    let action: () -> Void
    @FocusState private var focused: Bool
    var body: some View {
        Button(action: action) {
            Image(systemName: "chevron.right").font(.appSystem(size: 9, weight: .medium))
                .rotationEffect(.degrees(open ? 90 : 0))
                .foregroundStyle(P.text3).frame(width: 20, height: Space.scaled(24))
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain).focused($focused).focusEffectDisabled().focusRing(focused)
        .onKeyPress(.leftArrow) { if open { action() }; return .handled }
        .onKeyPress(.rightArrow) { if !open { action() }; return .handled }
        .accessibilityLabel((open ? "Collapse " : "Expand ") + label)
        .help((open ? "Collapse " : "Expand ") + label)
    }
}

/// The sidebar's filter (⌘F): a plain SwiftUI field drawn entirely from theme tokens, so it never inherits
/// AppKit search-field bezels, insets or clipping (Increase Contrast included). ⎋ clears it, then leaves it.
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
