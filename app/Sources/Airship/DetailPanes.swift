import SwiftUI
import AppKit

/// Helpers the sidebar and the pages share.
@MainActor enum PanelNav {
    /// Moves that need the operator (rolled back, frozen, cleanup pending), narrowed by the search; one per id.
    static func moveCount(_ store: AirshipStore) -> Int { moves(store).filter(\.isTerminal).count }

    /// Every move any host reports, newest first, narrowed by the search; one per id.
    static func moves(_ store: AirshipStore) -> [MoveRecord] {
        var seen = Set<String>()
        let all: [MoveRecord] = store.hosts.flatMap { store.frames[$0]?.moves ?? [] }
        let shown = all.filter { m in
            guard m.state != "done", store.matchesFilter(any: [m.unit, m.from, m.to]) else { return false }
            return m.id.map { seen.insert($0).inserted } ?? true
        }
        // Stuck moves first, then the newest.
        func rank(_ m: MoveRecord) -> (Int, Double) { (m.isTerminal ? 0 : 1, -(m.updated ?? m.started ?? 0)) }
        return shown.sorted { rank($0) < rank($1) }
    }
}

/// The detail column (app.md §3): the selected unit's terminal, or the selected page.
struct DetailView: View {
    @Environment(AirshipStore.self) private var store
    @State private var shell = ShellState.shared

    var body: some View {
        @Bindable var store = store
        Group {
            if let session = store.pendingSession {
                if session.target != nil { SessionWorkspace(session: session) }
                else { NewSessionPane(session: session) }
            } else if let term = store.terminal {
                UnitWorkspace(term: term).id(term.id)
                    .modifier(ExplorerPresentation(fullHeight: false))
            } else {
                switch shell.page {
                case .needsYou: NeedsYouPane()
                case .moves: MovesPane()
                case .history: HistoryPane()
                }
            }
        }
        .tourAnchor(.terminal)
        .overlay { if GuidedTour.shared.usesExample && store.terminal == nil { TourTerminalExample() } }
        .background { ThemeBackdrop() }
    }
}

// MARK: Needs You

/// The inbox (§6.3): every decision and dialog as a card, in a readable column on the leading edge.
struct NeedsYouPane: View {
    @Environment(AirshipStore.self) private var store

    var body: some View {
        let items = NeedsYou.items(store)
        let current = ShellActions.currentItemID(store)
        if items.isEmpty && store.evacuateOffer == nil {
            EmptyPane()
        } else {
            ScrollViewReader { proxy in
                ScrollView {
                    VStack(alignment: .leading, spacing: 12) {
                        if let reason = store.evacuateOffer { EvacuateBanner(reason: reason) }
                        ForEach(items) { item in
                            Group {
                                switch item {
                                case .decision(let host, let decision): DecisionCard(host: host, decision: decision, current: item.id == current)
                                case .dialog(let host, let target, let blocked, let adoptFirst, let canAnswer, let owner):
                                    DialogCard(host: host, target: target, blocked: blocked, owner: owner, adoptFirst: adoptFirst, canAnswer: canAnswer, current: item.id == current)
                                }
                            }
                            .id(item.id)
                        }
                    }
                    .frame(maxWidth: 760, alignment: .leading)
                    .padding(20)
                    .frame(maxWidth: .infinity, alignment: .leading)
                }
                .onChange(of: store.focusedDecision) { _, id in focus(id, proxy) }
                .onAppear {
                    // ⌥⌘J from a terminal closes it first; the request is waiting when this pane appears.
                    DispatchQueue.main.asyncAfter(deadline: .now() + 0.1) { focus(store.focusedDecision, proxy) }
                }
            }
        }
    }

    private func focus(_ id: String?, _ proxy: ScrollViewProxy) {
        guard let id else { return }
        withAnimation(Motion.reduced ? nil : Motion.panel) { proxy.scrollTo("decision-" + id, anchor: .top) }
        store.focusedDecision = nil
    }
}

/// What the detail shows with nothing to answer: no machines, nothing running, or nothing needing you.
struct EmptyPane: View {
    @Environment(AirshipStore.self) private var store

    var body: some View {
        EmptyState {
            Text(store.hosts.isEmpty && store.connection != .connected ? store.connection.title : store.hosts.isEmpty ? "Set up this Mac to get started." : store.allHostsEmpty ? "Ready for your first agent." : "You’re all caught up.")
                .textStyle(.body).foregroundStyle(P.text2)
            ViewThatFits(in: .horizontal) {
                HStack(spacing: Space.controlGap) { actions }
                VStack(spacing: Space.controlGap) { actions }
            }
        }
    }

    @ViewBuilder private var actions: some View {
        if store.hosts.isEmpty && store.connection != .connected {
            AButton("Reconnect", kind: .secondary) { store.recoverConnection() }
        } else if store.hosts.isEmpty {
            AButton("Set up this Mac", kind: .primary) { store.onboarding = 1 }
        } else {
            AButton("New", kind: .primary, help: Shortcuts.help("New orchestrator", .new)) { store.beginNew() }
            AButton("Take the tour", kind: .quiet, help: Shortcuts.help("Take the Tour", .tour)) { GuidedTour.shared.start(store) }
            if store.allHostsEmpty { AButton("Add machine…", kind: .quiet) { store.sheet = .addHost } }
        }
    }
}

// MARK: Moves

/// Every move the hosts report (§6.3, app.md §9.4): unit, route, state, last update and the actions a stuck move
/// offers. Double-click or ⏎ opens Details.
struct MovesPane: View {
    @Environment(AirshipStore.self) private var store
    @State private var selection: String?
    @State private var rollback: MoveRecord?

    struct Row: Identifiable { let id: String; let move: MoveRecord }

    var body: some View {
        let rows = PanelNav.moves(store).enumerated().map { Row(id: $1.id ?? "move-\($0)", move: $1) }
        Group {
            if rows.isEmpty {
                EmptyState {
                    Text("Drag a unit to another machine to move it.").textStyle(.body).foregroundStyle(P.text2)
                }
            } else {
                Table(rows, selection: $selection) {
                    TableColumn("Unit") { r in
                        Label {
                            Text(Self.name(r.move)).lineLimit(1)
                        } icon: {
                            Image(systemName: r.move.state == "frozen" ? "exclamationmark.octagon.fill" : r.move.isTerminal ? "exclamationmark.triangle.fill" : "arrow.right.circle")
                                .foregroundStyle(r.move.state == "frozen" ? P.badFg : r.move.isTerminal ? P.warnFg : P.text2)
                        }
                        .help(MovePhase.explanation(r.move))
                    }
                    .width(min: 90, ideal: 110)
                    TableColumn("Route") { r in
                        ViewThatFits(in: .horizontal) {
                            Text("\(store.label(r.move.from ?? "?")) → \(store.label(r.move.to ?? "?"))").fixedSize()
                            Text("\(store.label(r.move.from ?? "?")) →\n\(store.label(r.move.to ?? "?"))").lineLimit(2)
                        }
                        .font(.appSystem(size: 12)).foregroundStyle(P.text2)
                        .help("\(store.label(r.move.from ?? "?")) → \(store.label(r.move.to ?? "?"))")
                    }
                    .width(min: 90, ideal: 100)
                    TableColumn("State") { r in
                        Text(Self.state(r.move)).font(.appSystem(size: 12)).lineLimit(2).fixedSize(horizontal: false, vertical: true)
                            .foregroundStyle(r.move.state == "frozen" ? P.badFg : r.move.isTerminal ? P.warnFg : P.text)
                            .help(MovePhase.explanation(r.move))
                    }
                    .width(min: 120, ideal: 160)
                    TableColumn("When") { r in
                        Text(Self.updated(r.move)).font(.appSystem(size: 11)).foregroundStyle(P.text2).monospacedDigit().lineLimit(2)
                    }
                    .width(min: 50, ideal: 56, max: 120)
                    TableColumn("Actions") { r in actions(r.move) }
                        .width(min: 90, ideal: 100)
                }
                .contextMenu(forSelectionType: String.self) { ids in
                    if let id = ids.first, let move = rows.first(where: { $0.id == id })?.move { PanelMenuItems(items: menuItems(move)) }
                } primaryAction: { ids in
                    if let id = ids.first, let move = rows.first(where: { $0.id == id })?.move, let mid = move.id { store.sheet = .details(mid) }
                }
            }
        }
        .modifier(ATableFinish())
        .sheet(item: $rollback) { BringBackSheet(move: $0).environment(store) }
    }

    static func name(_ m: MoveRecord) -> String {
        m.unit.map { u in m.from.map { u.hasPrefix($0 + ":") ? String(u.dropFirst($0.count + 1)) : u } ?? u } ?? "unit"
    }
    static func state(_ m: MoveRecord) -> String {
        switch m.state {
        case "frozen": return "Frozen at \(MovePhase.label(m.failed_phase ?? m.phase))"
        case "rolled_back": return "Rolled back at \(MovePhase.label(m.failed_phase ?? m.phase))"
        case "release_pending": return "Cleanup pending"
        default: return "Moving · \(MovePhase.label(m.phase))"
        }
    }
    static func updated(_ m: MoveRecord) -> String {
        if m.state == "frozen", let at = m.self_heal_at { return "back at \(Fmt.clock(at))" }
        let s = Fmt.elapsed(since: m.updated ?? m.started)
        return s.isEmpty ? "—" : s + " ago"
    }

    /// One control per row: the primary action, with the alternative in its menu (a pull-down with a primary action).
    @ViewBuilder private func actions(_ move: MoveRecord) -> some View {
        if let id = move.id {
            switch move.state {
            case "rolled_back":
                HStack(spacing: 2) {
                    if store.movesEnabled, let retry = PendingMove.recovery(move) {
                        AButton("Retry", size: .sm, help: "Move the original session again to " + store.label(retry.to)) { store.sheet = .move(retry) }
                    } else {
                        AButton("Details", size: .sm, help: "Inspect the original move") { store.sheet = .details(id) }
                    }
                    if store.movesEnabled, let source = MoveSource.recovery(move) {
                        AIconMenu(width: 24, help: "Move options") {
                            Menu("Another Host") {
                                ForEach(store.hosts.filter { $0 != source.host }, id: \.self) { host in
                                    Button(store.label(host)) { store.sheet = .move(PendingMove(source: source, to: host)) }
                                }
                            }
                            Button("Details") { store.sheet = .details(id) }
                        }
                    }
                }
            case "frozen":
                HStack(spacing: 2) {
                    AButton("Retry", size: .sm, help: "Retry the move") { store.perform(["move", "resume", id]) }
                    AIconMenu(width: 24, help: "Move options") {
                        Button("Bring Back…") { rollback = move }
                        Button("Details") { store.sheet = .details(id) }
                    }
                }
            case "release_pending":
                Button("Finish") { store.perform(["move", "resume", id]) }.help("Finish the cleanup on \(store.label(move.from ?? "the source"))").modifier(RowControl())
            default:
                Button("Details") { store.sheet = .details(id) }.modifier(RowControl())
            }
        }
    }

    private func menuItems(_ move: MoveRecord) -> [AMenuItem] {
        var items: [AMenuItem] = []
        if let id = move.id {
            items.append(AMenuItem("Details") { store.sheet = .details(id) })
            switch move.state {
            case "rolled_back":
                if store.movesEnabled, let retry = PendingMove.recovery(move) { items.append(AMenuItem("Retry", separatorBefore: true) { store.sheet = .move(retry) }) }
            case "frozen":
                items.append(AMenuItem("Retry", separatorBefore: true) { store.perform(["move", "resume", id]) })
                items.append(AMenuItem("Bring Back…") { rollback = move })
            case "release_pending": items.append(AMenuItem("Finish", separatorBefore: true) { store.perform(["move", "resume", id]) })
            default: break
            }
        }
        if let hint = move.hint { items.append(AMenuItem("Copy Remedy", key: Shortcuts.key(.copyCommand), separatorBefore: true) { copyText(hint) }) }
        return items
    }
}

/// A compact custom control sized to its label, for a table cell.
struct RowControl: ViewModifier {
    func body(content: Content) -> some View { content.buttonStyle(.airship(size: .sm)).menuStyle(.borderlessButton).fixedSize() }
}

/// Bring back (§6.8): "Only if box-b is off or gone", Cancel · a destructive "box-b is down — bring back".
struct BringBackSheet: View {
    @Environment(AirshipStore.self) var store
    @Environment(\.dismiss) var dismiss
    let move: MoveRecord
    var body: some View {
        let from = move.from ?? "source", to = move.to ?? "destination"
        ASheet("Bring back on \(from)?", width: .narrow, onCancel: { dismiss() }) {
            HStack(spacing: Space.x4) {
                Text("Only if \(to) is off or gone").textStyle(.small).foregroundStyle(P.text)
                Info("If \(to) returns with a running copy you will be asked which to keep.", size: .sm)
            }
        } footer: {
            ASheetActions(primary: "\(to) is down — bring back", primaryKind: .destructiveFilled, onCancel: { dismiss() }) {
                if let id = move.id { store.perform(["move", "rollback", id, "--dest-down=\(to)", "--operator"]) }
                dismiss()
            }
        }
    }
}

// MARK: History

/// Closed units on every host (app.md §5.1): name, host, when it closed, and Resume / Forget.
struct HistoryPane: View {
    @Environment(AirshipStore.self) private var store
    @State private var selection: String?

    struct Row: Identifiable { let id: String; let host: String; let entry: HistoryEntry }

    var body: some View {
        let rows = store.hosts.flatMap { h in (store.frames[h]?.history ?? []).filter { store.matchesFilter($0.name ?? $0.id ?? "") }.map { Row(id: "\(h):\($0.id ?? $0.name ?? "")", host: h, entry: $0) } }
            .sorted { ($0.entry.closed ?? 0) > ($1.entry.closed ?? 0) }
        if rows.isEmpty {
            EmptyState {
                Text("Closed units appear here.").textStyle(.body).foregroundStyle(P.text2)
            }
        } else {
            Table(rows, selection: $selection) {
                TableColumn("Name") { r in
                    Label {
                        Text(r.entry.name ?? r.entry.id ?? "Session").lineLimit(1)
                    } icon: {
                        Image(systemName: r.entry.failed ? "xmark.circle" : "checkmark.circle").foregroundStyle(r.entry.failed ? P.badFg : P.text2)
                    }
                    .help(r.entry.last_line ?? "")
                }
                .width(min: 110, ideal: 170)
                TableColumn("Host") { r in Text(store.label(r.host)).foregroundStyle(P.text2) }
                    .width(min: 70, ideal: 100)
                TableColumn("Closed") { r in
                    Text(r.entry.closed.map { "\(Fmt.elapsed(since: $0)) ago" } ?? "—").foregroundStyle(P.text2).monospacedDigit()
                }
                .width(min: 60, ideal: 80)
                TableColumn("Actions") { r in
                    HStack(spacing: 6) {
                        Button("Resume") { resume(r) }.disabled(!r.entry.isResumable).help(r.entry.isResumable ? "Resume in a terminal" : "Not resumable")
                        Button("Forget") { forget(r) }.help("Forget this session · press again to confirm")
                    }
                    .buttonStyle(.airship(size: .sm))
                    .controlSize(.small)
                }
                .width(min: 140, ideal: 150)
            }
            .contextMenu(forSelectionType: String.self) { ids in
                if let id = ids.first, let r = rows.first(where: { $0.id == id }) {
                    PanelMenuItems(items: [AMenuItem("Resume", disabledReason: r.entry.isResumable ? nil : "Not resumable") { resume(r) },
                                           AMenuItem("Forget", destructive: true, separatorBefore: true) { forget(r) }])
                }
            } primaryAction: { ids in
                if let id = ids.first, let r = rows.first(where: { $0.id == id }) { resume(r) }
            }
            .modifier(ATableFinish())
        }
    }

    private func resume(_ r: Row) {
        guard r.entry.isResumable, let id = r.entry.id else { return }
        Task {
            let e = await store.action(["history", "resume", id], host: r.host)
            if e.succeeded { ShellState.shared.activate(RowID.unit(host: r.host, name: e.data?["unit"]?["name"]?.string ?? r.entry.name ?? id).key, store, focusTerminal: true) }
        }
    }
    private func forget(_ r: Row) {
        guard let id = r.entry.id else { return }
        ShellActions.confirm(.historyForget, store, message: "Forget \(r.entry.name ?? "this session")?", verb: "Forget") { store.perform(["history", "forget", id], host: r.host) }
    }
}
