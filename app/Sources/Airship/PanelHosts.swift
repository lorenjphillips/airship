import SwiftUI
import AppKit

// MARK: Host section

/// One host (§6.4): sticky header, framework banner, ORCHESTRATORS / LANES / AGENTS groups, arriving ghosts,
/// other panes and history. Drop target for moves.
struct HostSection: View {
    @Environment(AirshipStore.self) var store
    @Environment(PanelSelection.self) private var selection
    let host: String
    @State private var targeted = false
    @State private var historyOpen = false

    var body: some View {
        let status = store.frames[host]
        let failing = store.drag != nil && store.drag?.host != host && store.dropChecks[host]?.verdict == "fail"
        Section {
            VStack(alignment: .leading, spacing: 0) {
                if let f = status?.framework, let code = ["framework_missing", "framework_incompatible"].first(where: { f.warningCodes.contains($0) }) {
                    ABanner(tone: .warn, text: "Framework unavailable · core only",
                            info: f.warningMessage(code) ?? "The framework was not found on \(store.label(host)), so lane roles are off until it is installed or compatible",
                            actions: [AToastAction("Settings") { store.settingsTab = "Framework"; store.settingsOpen = true }])
                        .padding(.vertical, Space.x4)
                }
                if let error = status?.error, status?.reachable == false {
                    Text(error.message ?? "Host error").textStyle(.caption).foregroundStyle(P.warnFg).lineLimit(2)
                        .padding(.leading, Space.textEdge).padding(.trailing, Space.gutter).padding(.vertical, Space.x4)
                }
                if status == nil {
                    LoadingBlock()
                } else {
                    ForEach(["orchestrator", "lane", "agent"], id: \.self) { role in
                        let rows = (status?.units ?? []).filter { $0.roleName == role && store.matchesFilter($0.displayName) }.sorted { $0.displayName < $1.displayName }
                        if !rows.isEmpty {
                            AGroupHeader(role == "orchestrator" ? "Orchestrators" : role == "lane" ? "Lanes" : "Agents")
                            // Identified by the selection key so `scrollTo` reaches rows the lazy stack has not built yet.
                            ForEach(rows.map { (RowID.unit(host: host, name: $0.displayName).key, $0) }, id: \.0) { UnitRow(host: host, unit: $0.1) }
                        }
                    }
                    ForEach((status?.moves ?? []).filter { $0.to == host && !$0.isTerminal && $0.state != "done" && store.matchesFilter(any: [$0.unit, $0.from, $0.to]) }, id: \.id) { move in
                        ARow(title: move.unit.map { $0.components(separatedBy: ":").last ?? $0 } ?? "unit", secondary: "from \(move.from ?? "source") · \(MovePhase.label(move.phase))", ghost: true) {
                            Circle().stroke(P.text3, lineWidth: 1.25).frame(width: 7, height: 7)
                        }
                    }
                    // One empty state speaks for every empty host (§6.7); "No units" only marks an empty host among busy ones.
                    if (status?.units ?? []).isEmpty, (status?.other ?? []).isEmpty, (status?.history ?? []).isEmpty, !store.allHostsEmpty {
                        Text("No units").textStyle(.caption).foregroundStyle(P.text3).padding(.leading, Space.textEdge).frame(height: Space.rowH1)
                    }
                    OtherPanes(host: host)
                    let history = (status?.history ?? []).filter { store.matchesFilter($0.name ?? $0.id ?? "") }
                    if !history.isEmpty {
                        ADisclosure("History", count: history.count, isExpanded: $historyOpen) {
                            ForEach(history, id: \.id) { HistoryRow(host: host, entry: $0) }
                        }
                        .onAppear { if store.filterActive { historyOpen = true }; revealHistory() }
                        .onChange(of: selection.id) { revealHistory() }
                        .onChange(of: ShellState.shared.filterText) { if store.filterActive { historyOpen = true } }
                    }
                }
            }
            .padding(.bottom, store.allHostsEmpty ? 0 : Space.sectionGap)
            .background(targeted && !failing ? P.accentSoft : .clear)
            .opacity(failing ? 0.4 : 1)
            .animation(Motion.hover, value: targeted)
            .dropDestination(for: String.self) { items, _ in
                guard let text = items.first, let source = MoveSource.decode(text) else { return false }
                store.drop(source, to: host); return true
            } isTargeted: { targeted = $0 }
        } header: {
            PanelHostHeader(host: host, targeted: $targeted).id(RowID.host(host).key)
        }
    }
    private func revealHistory() {
        if case .history(let h, _)? = selection.id.flatMap(RowID.init(key:)), h == host { historyOpen = true }
    }

}

/// `AHostHeader` (§3.11): reachability dot, label, id, "this Mac"; right: permission pill, memory meter,
/// capacity, `more`. Below 380 pt the capacity hides first, then the meter, then "this Mac".
struct PanelHostHeader: View {
    @Environment(AirshipStore.self) var store
    @Environment(\.panelWidth) private var width
    let host: String
    @Binding var targeted: Bool
    @State private var more = false

    var body: some View {
        let status = store.frames[host]
        let stale = store.isStale(host)
        let label = store.label(host)
        let isLocal = store.inventory.first { $0.id == host }?.isLocal == true
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 0) {
                // Match the row mark and text columns, including changes to the shared edge tokens.
                ZStack {
                    if stale { Circle().stroke(P.warnDot, style: StrokeStyle(lineWidth: P.hairline, dash: [Space.x2, Space.x2])).frame(width: Space.x6, height: Space.x6) }
                    else { ADot(color: P.text3, size: Space.x6) }
                }
                .frame(width: Space.x16, height: Space.x16)
                .frame(width: Space.markCol, alignment: .leading)
                .padding(.trailing, Space.textEdge - Space.gutter - Space.markCol)
                .help(stale ? "Not reporting" : "Reporting")
                HStack(spacing: Space.x6) {
                    Text(label).textStyle(.heading).foregroundStyle(stale ? P.text2 : P.text).lineLimit(1).truncationMode(.tail).layoutPriority(1)
                    if label != host, width >= 380 { Text(host).textStyle(.monoCaption).foregroundStyle(P.text3).lineLimit(1) }
                    if isLocal, width >= 400 { Text("this Mac").textStyle(.caption).foregroundStyle(P.text3).lineLimit(1).fixedSize() }
                }
                Spacer(minLength: Space.x8)
                HStack(spacing: Space.x8) {
                    APill(help: "Permissions · \(PermissionMark.label(store.permissions(host)?.mode))", key: Shortcuts.key(.permissions), action: { store.sheet = .permissions(host) }) {
                        PermissionMark(store.permissions(host)?.mode, stale: staleNote)
                    }
                    if width >= 420, let free = status?.metrics?.mem_free_pct {
                        AMeterBars(fraction: max(0, min(1, (100 - free) / 100))).help("\(Int(free.rounded()))% memory free")
                    }
                    if width >= 460, let c = status?.capacity, let slots = c.slots {
                        Text(c.label ?? "").textStyle(.caption).foregroundStyle(P.text3).lineLimit(1).fixedSize()
                            .help("\(c.used ?? 0) of \(slots) slots" + ((c.heavy_slots ?? 0) > 0 ? " · heavy \(c.heavy_used ?? 0) of \(c.heavy_slots ?? 0)" : ""))
                    }
                    AIconButton(.more, help: "More") { more = true }
                        .popover(isPresented: $more, arrowEdge: .bottom) { AMenu(items: menu) { more = false } }
                }
                .fixedSize().layoutPriority(1)
            }
            .frame(height: store.allHostsEmpty ? Space.rowH1 : Space.hostH)
            if stale {
                TimelineView(.periodic(from: .now, by: 5)) { c in
                    Text("not reporting · \(Fmt.elapsed(since: store.lastSeen[host]?.timeIntervalSince1970, now: c.date))").textStyle(.caption).foregroundStyle(P.warnFg).lineLimit(1)
                }
                .padding(.leading, Space.textEdge - Space.gutter)
                .padding(.bottom, Space.x4)
            }
            if let source = store.drag, source.host != host {
                dropChip.padding(.leading, Space.textEdge - Space.gutter).padding(.bottom, Space.x4)
            }
        }
        .padding(.horizontal, Space.gutter)
        .background(P.sidebar)
        .contentShape(Rectangle())
        .contextMenu { PanelMenuItems(items: menu) }
        .dropDestination(for: String.self) { items, _ in
            guard let text = items.first, let source = MoveSource.decode(text) else { return false }
            store.drop(source, to: host); return true
        } isTargeted: { targeted = $0 }
        .accessibilityElement(children: .contain)
        .accessibilityLabel("\(label), \(PermissionMark.label(store.permissions(host)?.mode))")
    }

    private var staleNote: String? {
        let p = store.permissions(host)
        if p?.policy_stale == true { return "\(host) hasn't received the change yet (unreachable)" }
        if let d = p?.degraded, !d.isEmpty { return d.map { "\($0.key): \($0.value)" }.sorted().joined(separator: "\n") }
        return nil
    }

    @ViewBuilder private var dropChip: some View {
        if let c = store.dropChecks[host] {
            if c.verdict == "fail" { AChip(c.headline ?? c.checks?.first { $0.grade == "fail" }?.heading ?? "cannot move", tone: .bad) }
            else if c.verdict == "wait" { AChip("waits: \(c.headline ?? "idle")", tone: .warn) }
            else {
                let n = (c.checks ?? []).filter { $0.grade == "warn" }.count
                AChip(n > 0 ? "drop to move · \(n) \(n == 1 ? "warning" : "warnings")" : "drop to move", tone: n > 0 ? .warn : .info)
            }
        } else { AChip("checking…", loading: true) }
    }

    private var menu: [AMenuItem] {
        return [AMenuItem("Permissions…", key: Shortcuts.key(.permissions)) { store.sheet = .permissions(host) },
                AMenuItem("Models…", key: Shortcuts.key(.hostModels)) { store.settingsModelHost = host; store.settingsTab = "Models"; store.settingsOpen = true },
                AMenuItem("Doctor", key: Shortcuts.key(.doctor)) { Task { let e = await store.action(["doctor"], host: host); store.sheet = .checks(e.data(as: CheckReport.self)?.checks ?? []) } },
                AMenuItem("Reap finished lanes", key: Shortcuts.key(.reap)) { store.perform(["reap"], host: host) },
                AMenuItem("Evacuate…", key: Shortcuts.key(.evacuate), separatorBefore: true) { store.sheet = .evacuate(host) },
                AMenuItem("Remove host…", destructive: true, disabledReason: store.inventory.first(where: { $0.id == host })?.isLocal == true ? "This Mac cannot be removed" : nil) { store.sheet = .removeHost(host) }]
    }
}
