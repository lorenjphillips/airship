import SwiftUI
import AppKit

@MainActor enum PanelNav {
    static func moveCount(_ store: AirshipStore) -> Int { moves(store).filter(\.isTerminal).count }

    static func moves(_ store: AirshipStore) -> [MoveRecord] {
        var seen = Set<String>()
        let all: [MoveRecord] = store.hosts.flatMap { store.frames[$0]?.moves ?? [] }
        let shown = all.filter { m in
            guard m.state != "done", store.matchesFilter(any: [m.unit, m.from, m.to]) else { return false }
            return m.id.map { seen.insert($0).inserted } ?? true
        }
        func rank(_ m: MoveRecord) -> (Int, Double) { (m.isTerminal ? 0 : 1, -(m.updated ?? m.started ?? 0)) }
        return shown.sorted { rank($0) < rank($1) }
    }
}

struct DetailView: View {
    @Environment(AirshipStore.self) private var store
    @State private var shell = ShellState.shared

    var body: some View {
        @Bindable var store = store
        Group {
            if let draft = store.pendingSession {
                NewThreadPane(draft: draft)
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
            AButton("New", kind: .primary, help: Shortcuts.help("New thread", .new)) { store.beginNew() }
            AButton("Take the tour", kind: .quiet, help: Shortcuts.help("Take the Tour", .tour)) { GuidedTour.shared.start(store) }
            if store.allHostsEmpty { AButton("Add machine…", kind: .quiet) { store.sheet = .addHost } }
        }
    }
}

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

struct RowControl: ViewModifier {
    func body(content: Content) -> some View { content.buttonStyle(.airship(size: .sm)).menuStyle(.borderlessButton).fixedSize() }
}

struct BringBackSheet: View {
    @Environment(AirshipStore.self) var store
    @Environment(\.dismiss) var dismiss
    let move: MoveRecord
    var body: some View {
        let to = move.to ?? "destination", name = move.to.map { store.label($0) } ?? "destination"
        ASheet("Bring back on \(move.from.map { store.label($0) } ?? "source")?", width: .narrow, onCancel: { dismiss() }) {
            HStack(spacing: Space.x4) {
                Text("Only if \(name) is off or gone").textStyle(.small).foregroundStyle(P.text)
                Info("If \(name) returns with a running copy you will be asked which to keep.", size: .sm)
            }
        } footer: {
            ASheetActions(primary: "\(name) is down — bring back", primaryKind: .destructiveFilled, onCancel: { dismiss() }) {
                if let id = move.id { store.perform(["move", "rollback", id, "--dest-down=\(to)", "--operator"]) }
                dismiss()
            }
        }
    }
}

struct HistoryPane: View {
    @Environment(AirshipStore.self) private var store
    @State private var selection: String?
    @State private var collapsed = Set<String>()
    @State private var requested = Set<String>()

    var body: some View {
        let answering = Set(store.hosts.filter(store.isAnswering))
        content.task(id: answering) {
            store.loadHistory(answering.subtracting(requested))
            requested.formUnion(answering)
        }
    }

    @ViewBuilder private var content: some View {
        let groups = HistoryGroup.groups(store.hosts.flatMap { host in (store.frames[host]?.history ?? []).map { (host, $0) } }, units: store.units)
            .compactMap { group in group.filtered { store.matchesFilter(any: $0) } }
        if groups.isEmpty {
            EmptyState {
                Text("Closed units appear here.").textStyle(.body).foregroundStyle(P.text2)
            }
        } else {
            let entries = Dictionary(groups.flatMap { [$0.row] + $0.rows }.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
            let focused = ShellState.shared.historyFocus.flatMap { focus in
                entries.values.filter { $0.host == focus.host && [$0.entry?.name, $0.entry?.unit_id].contains(focus.unit) }.max { $0.closed < $1.closed }?.id
            }
            Table(of: HistoryRow.self, selection: $selection) {
                TableColumn("Name") { r in
                    Label {
                        VStack(alignment: .leading, spacing: 2) {
                            Text(r.title).fontWeight(r.isGroup ? .medium : .regular).help(r.entry?.name ?? r.title).lineLimit(1)
                            ForEach(Array(r.questions.enumerated()), id: \.offset) { _, question in
                                Text(question).textStyle(.caption).foregroundStyle(P.warnFg).lineLimit(2)
                            }
                        }
                    } icon: {
                        Image(systemName: r.symbol).foregroundStyle(r.entry?.failed == true ? P.badFg : P.text2)
                    }
                    .help(r.detail)
                }
                .width(min: 110, ideal: 170)
                TableColumn("Host") { r in Text(r.host.map(store.label) ?? "").foregroundStyle(P.text2) }
                    .width(min: 70, ideal: 100)
                TableColumn("Closed") { r in
                    Text(r.entry.map { $0.closed.map { "\(Fmt.elapsed(since: $0)) ago" } ?? "—" } ?? "").foregroundStyle(P.text2).monospacedDigit()
                }
                .width(min: 60, ideal: 80)
                TableColumn("Actions") { r in
                    if let entry = r.entry {
                        HStack(spacing: 6) {
                            Button("Resume") { resume(r) }.disabled(!entry.isResumable).help(entry.isResumable ? "Resume in a terminal" : "Not resumable")
                            Button("Forget") { forget(r) }.help("Forget this session · press again to confirm")
                        }
                        .buttonStyle(.airship(size: .sm))
                        .controlSize(.small)
                    }
                }
                .width(min: 140, ideal: 150)
            } rows: {
                ForEach(groups) { group in
                    if group.rows.isEmpty { TableRow(group.row) }
                    else {
                        DisclosureTableRow(group.row, isExpanded: expansion(group.id)) {
                            ForEach(group.rows) { TableRow($0) }
                        }
                    }
                }
            }
            .contextMenu(forSelectionType: String.self) { ids in
                if let id = ids.first, let r = entries[id], let entry = r.entry {
                    PanelMenuItems(items: [AMenuItem("Resume", disabledReason: entry.isResumable ? nil : "Not resumable") { resume(r) },
                                           AMenuItem("Forget", destructive: true, separatorBefore: true) { forget(r) }])
                }
            } primaryAction: { ids in
                if let id = ids.first, let r = entries[id] { resume(r) }
            }
            .modifier(ATableFinish())
            .onChange(of: focused, initial: true) { _, id in
                guard let id else { return }
                selection = id; ShellState.shared.historyFocus = nil
            }
        }
    }

    private func expansion(_ id: String) -> Binding<Bool> {
        Binding(get: { store.filterActive || !collapsed.contains(id) }, set: { guard !store.filterActive else { return }; if $0 { collapsed.remove(id) } else { collapsed.insert(id) } })
    }
    private func resume(_ r: HistoryRow) {
        guard let entry = r.entry, let host = r.host, entry.isResumable, let id = entry.id else { return }
        Task {
            let e = await store.action(["history", "resume", id], host: host)
            if e.succeeded { ShellState.shared.activate(RowID.unit(host: host, name: e.data?["unit"]?["name"]?.string ?? entry.name ?? id).key, store, focusTerminal: true) }
        }
    }
    private func forget(_ r: HistoryRow) {
        guard let entry = r.entry, let host = r.host, let id = entry.id else { return }
        ShellActions.confirm(.historyForget, store, message: "Forget \(entry.name ?? "this session")?", verb: "Forget") { store.perform(["history", "forget", id], host: host) }
    }
}
