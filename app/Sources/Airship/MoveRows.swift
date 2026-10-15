import SwiftUI
import AppKit

// MARK: Moves strip

/// The MOVES section of the list (§6.3): one 36 h row per terminal-state move with its state chip, the full
/// explanation behind an `Info`, and `sm` `quiet` actions. "Bring back…" opens a `narrow` sheet, never an alert.
struct MovesStrip: View {
    @Environment(AirshipStore.self) var store
    @State private var rollback: MoveRecord?
    var body: some View {
        let records = terminalRecords
        if !records.isEmpty {
            VStack(alignment: .leading, spacing: 0) {
                ASectionTitle("Moves")
                ForEach(Array(records.enumerated()), id: \.offset) { _, move in
                    MoveRow(move: move) { rollback = move }
                }
            }
            .padding(.bottom, Space.sectionGap)
            .sheet(item: $rollback) { BringBackSheet(move: $0).environment(store) }
        }
    }
    /// Terminal-state moves, narrowed by the ⌘F filter on the unit name while one is typed.
    private var terminalRecords: [MoveRecord] {
        var seen = Set<String>()
        return store.hosts.flatMap { store.frames[$0]?.moves ?? [] }.filter { m in
            guard m.isTerminal, store.matchesFilter(any: [m.unit, m.from, m.to]) else { return false }
            return m.id.map { seen.insert($0).inserted } ?? true
        }
    }
}

/// One terminal-state move (36 h): dot, name, state chip, the route line with its `Info`, and the actions.
/// The name is read first, so it outranks the chip; below 420 pt the actions fold into one `more` menu.
private struct MoveRow: View {
    @Environment(AirshipStore.self) var store
    @Environment(\.panelWidth) private var width
    let move: MoveRecord
    let bringBack: () -> Void
    @State private var hover = false
    @State private var more = false
    @State private var anotherHost = false
    @FocusState private var focused: Bool
    var body: some View {
        let chip = MovePhase.stateChip(move.state)
        let name = move.unit.map { u in move.from.map { u.hasPrefix($0 + ":") ? String(u.dropFirst($0.count + 1)) : u } ?? u } ?? "unit"
        HStack(alignment: .top, spacing: 0) {
            ADot(color: move.state == "frozen" ? P.badDot : P.warnDot, size: 7).frame(width: 16, height: 18).frame(width: Space.markCol, alignment: .leading)
            VStack(alignment: .leading, spacing: Space.x2) {
                HStack(spacing: Space.x6) {
                    Text(name).textStyle(.bodyMedium).foregroundStyle(P.text).lineLimit(1).truncationMode(.tail).layoutPriority(2)
                    AChip(chip.text, tone: chip.tone, flexible: true).layoutPriority(1)
                    Spacer(minLength: Space.x8)
                    if width >= 420 {
                        actions(name: name).fixedSize()
                    } else {
                        AIconButton(.more, help: "Actions") { more = true }
                            .popover(isPresented: $more, arrowEdge: .bottom) { AMenu(items: actionItems(name: name) + menuItems) { more = false } }
                            // ⇧⌘M on a narrow column opens the host list from the folded menu's anchor.
                            .popover(isPresented: Binding(get: { anotherHost && width < 420 }, set: { anotherHost = $0 }), arrowEdge: .bottom) {
                                AMenu(items: hostItems(from: move.from ?? "", name: name)) { anotherHost = false }
                            }
                    }
                }
                HStack(spacing: Space.x4) {
                    Text("\(move.from ?? "?") → \(move.to ?? "?") · \(MovePhase.label(move.failed_phase ?? move.phase))").textStyle(.caption).foregroundStyle(P.text2).lineLimit(1)
                    Info(MovePhase.explanation(move), code: move.hint, size: .sm)
                    if move.state == "frozen", let at = move.self_heal_at { Text("· returns by itself at \(Fmt.clock(at))").textStyle(.caption).foregroundStyle(P.text2).lineLimit(1) }
                }
            }
        }
        .padding(.leading, Space.gutter).padding(.trailing, Space.x8).padding(.vertical, Space.x6)
        .frame(minHeight: Space.hostH)
        .background(hover ? P.hover : focused ? P.active : .clear, in: RoundedRectangle(cornerRadius: Radius.r2, style: .continuous))
        .overlay(alignment: .leading) { if focused { RoundedRectangle(cornerRadius: 1).fill(P.accent).frame(width: 2).padding(.vertical, Space.x2).padding(.leading, Space.x8) } }
        .padding(.horizontal, Space.x8)
        .contentShape(Rectangle())
        .onHover { hover = $0 }
        .animation(Motion.hover, value: hover)
        .focusable().focused($focused).focusEffectDisabled()
        .reportsRowFocus(focused, id: "move:\(move.id ?? name)")
        .panelRowKeys()
        .onChord("⏎") { primary(name: name) }
        .onChord("Space") { if let id = move.id { store.sheet = .details(id) } }
        .onChord("⌘I") { if let id = move.id { store.sheet = .details(id) } }
        .onChord(Shortcuts.key(.moveBringBack) ?? "⌥⌘B") { if move.state == "frozen", move.id != nil { bringBack() } }
        .onChord(Shortcuts.key(.moveAnotherHost) ?? "⇧⌘M") { if move.state == "rolled_back", move.id != nil { anotherHost = true } }
        .onChord(Shortcuts.key(.copyCommand) ?? "⇧⌘C") { if let hint = move.hint { copyText(hint) } }
        .contextMenu { PanelMenuItems(items: actionItems(name: name) + menuItems) }
        .accessibilityElement(children: .combine)
    }
    /// ⏎ on a focused row: Retry (rolled back), Finish (cleanup pending) or Retry (frozen).
    private func primary(name: String) {
        guard let id = move.id else { return }
        if move.state == "rolled_back", let from = move.from, let to = move.to { store.sheet = .move(PendingMove(source: MoveSource(host: from, name: name), to: to)) }
        else { store.perform(["move", "resume", id]) }
    }
    /// The row's actions as menu entries (narrow columns, context menu).
    private func actionItems(name: String) -> [AMenuItem] {
        guard let id = move.id else { return [] }
        var items: [AMenuItem] = []
        if move.state == "rolled_back", let from = move.from, let to = move.to {
            items.append(AMenuItem("Retry", key: Shortcuts.key(.rowPrimary)) { store.sheet = .move(PendingMove(source: MoveSource(host: from, name: name), to: to)) })
            items.append(AMenuItem("Another host…", key: Shortcuts.key(.moveAnotherHost)) { anotherHost = true })
        } else {
            items.append(AMenuItem(move.state == "release_pending" ? "Finish" : "Retry", key: Shortcuts.key(.rowPrimary)) { store.perform(["move", "resume", id]) })
            if move.state == "frozen" { items.append(AMenuItem("Bring back…", key: Shortcuts.key(.moveBringBack), action: bringBack)) }
        }
        return items
    }
    private func hostItems(from: String, name: String) -> [AMenuItem] {
        store.hosts.filter { $0 != from }.map { h in AMenuItem(store.label(h), id: h) { store.drop(MoveSource(host: from, name: name), to: h) } }
    }
    @ViewBuilder private func actions(name: String) -> some View {
        HStack(spacing: Space.x4) {
            if let id = move.id {
                if move.state == "rolled_back", let from = move.from, let to = move.to {
                    AButton("Retry", kind: .quiet, size: .sm, key: Shortcuts.key(.rowPrimary), help: "Check and move again") { store.sheet = .move(PendingMove(source: MoveSource(host: from, name: name), to: to)) }
                    AMenuButton("Another host", items: hostItems(from: from, name: name), help: Shortcuts.help("Move it somewhere else", .moveAnotherHost), isPresented: $anotherHost)
                } else {
                    AButton(move.state == "release_pending" ? "Finish" : "Retry", kind: .quiet, size: .sm, key: Shortcuts.key(.rowPrimary), help: move.state == "release_pending" ? "Finish the cleanup on the source" : "Resume the move") { store.perform(["move", "resume", id]) }
                    if move.state == "frozen" { AButton("Bring back…", kind: .quiet, size: .sm, help: Shortcuts.help("Bring it back on \(move.from ?? "the source")", .moveBringBack), action: bringBack) }
                }
            }
        }
    }
    private var menuItems: [AMenuItem] {
        var items: [AMenuItem] = []
        if let id = move.id { items.append(AMenuItem("Details", key: Shortcuts.key(.details), separatorBefore: true) { store.sheet = .details(id) }) }
        if let hint = move.hint { items.append(AMenuItem("Copy remedy", key: Shortcuts.key(.copyCommand)) { copyText(hint) }) }
        return items
    }
}

/// Bring back (`narrow`, §6.8): "Only if box-b is off or gone", Cancel · `destructiveFilled` "box-b is down — bring back".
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
