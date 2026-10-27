import SwiftUI
import AppKit

// MARK: Unit row

/// A unit (§6.5): `ARow` with the status mark, reason, chips, context meter and age; keyboard-selectable with
/// the full Unit menu on the row; Stop and Close arm an inline confirm (⏎ confirms, ⎋ cancels).
struct UnitRow: View {
    @Environment(AirshipStore.self) var store
    @Environment(PanelSelection.self) private var selection
    @Environment(\.panelWidth) private var width
    let host: String
    let unit: Unit
    @State private var armed: String?
    @State private var armTask: Task<Void, Never>?
    @State private var movePicker = false
    @State private var details = false
    @State private var hoverDetails: Task<Void, Never>?
    @FocusState private var focused: Bool

    private var rowID: RowID { .unit(host: host, name: unit.displayName) }
    private var id: String { rowID.key }
    private var source: MoveSource { MoveSource(host: host, name: unit.displayName) }

    var body: some View {
        let stale = store.isStale(host)
        let dragging = store.drag == source
        let index = ShellActions.visualUnits(store).firstIndex { $0.0 == host && $0.1.id == unit.id }
        ARow(title: unit.displayName, secondary: secondary, age: age, chips: chips, selected: selection.id == id, stale: stale, ghost: unit.activity == "moving",
             key: store.showNumbers && (index ?? 9) < 9 ? "⌘\((index ?? 0) + 1)" : nil, reservesKey: true,
             action: { selection.id = id; store.openTerminal(host, unit.displayName) }) {
            StatusGlyph(info: ActivityInfo(unit.activity, reason: unit.reason, since: unit.since, runtime: unit.runtime, staleNote: stale ? "Host not reporting" : nil))
        } trailing: {
            if let armed {
                AButton(armed == "stop" ? "Stop" : "Close", kind: .destructiveFilled, size: .sm, help: "Press again to confirm · ⎋ cancels") { fire() }
            } else if let count = unit.ctx_tokens, let limit = unit.ctx_limit, limit > 0, unit.caps?.refresh == true {
                AMeter(fraction: Double(count) / Double(limit))
                    .help("\(Fmt.tokens(count)) of \(Fmt.tokens(limit)) · refresh at limit (\(unit.ctx_limit_source ?? "unknown source"))")
            }
        }
        .id(id)
        .reveal(when: selection.id == id ? selection.revealKey : nil, id: id)
        .opacity(dragging ? 0.5 : 1)
        // The dashed outline sits exactly on the row's fill: inset by ARow's 8 pt outer padding, stroke inside.
        .overlay { if dragging { RoundedRectangle(cornerRadius: Radius.r2, style: .continuous).inset(by: 0.5).stroke(P.accent.opacity(0.6), style: StrokeStyle(lineWidth: 1, dash: [3, 3])).padding(.horizontal, Space.x8) } }
        .help(tooltip)
        .onHover { inside in
            hoverDetails?.cancel()
            guard inside, !details else { return }
            hoverDetails = Task { @MainActor in
                try? await Task.sleep(for: .milliseconds(600))
                if !Task.isCancelled, store.sheet == nil, !store.paletteOpen, store.drag == nil { details = true }
            }
        }
        .focusable().focused($focused).focusEffectDisabled()
        .reportsRowFocus(focused, id: id)
        .onChange(of: focused) { _, f in if f { selection.id = id } }
        .onChange(of: selection.id) { _, v in focused = v == id }
        .onChange(of: ShellState.shared.detailsRequest) { _, r in if r == rowID { ShellState.shared.detailsRequest = nil; details = true } }
        .panelRowKeys()
        .onChord("⏎") { if armed != nil { fire() } else { store.openTerminal(host, unit.displayName) } }
        .onChord("⎋") { if armed != nil { disarm() } else { selection.id = nil } }
        .onChord("⌘⏎") { store.sheet = .send(host, unit) }
        .onChord("Space") { details.toggle() }
        .onChord("⌘I") { details.toggle() }
        .onChord("⌥⌘,") { store.sheet = .models(host, unit) }
        .onChord("⌥⌘R") { if unit.caps?.refresh == true { store.perform(["refresh", unit.displayName], host: host) } }
        .onChord("⌥⌘A") { if unit.caps?.refresh == true { toggleAuto() } }
        .onChord("⌃⌘R") { store.perform(["restart", unit.displayName], host: host) }
        .onChord("⇧⌘R") { store.sheet = .rename(host, unit) }
        .onChord("⇧⌘M") { if unit.isDraggable { movePicker = true } }
        .onChord("⌘C") { copyText("\(host):\(unit.displayName)") }
        .onChord("⌃⌘.") { armed == "stop" ? fire() : arm("stop") }
        .onChord("⌘.") { if armed != nil { disarm() } else { selection.id = nil } }   // ⌘. only ever cancels (§8.4)
        .onChord("⌘⌫") { armed == "close" ? fire() : arm("close") }
        .onChord("⌥⌘P") { store.sheet = .permissions(host) }
        .onChord("⌥⇧⌘,") { store.settingsModelHost = host; store.settingsTab = "Models"; store.settingsOpen = true }
        .onChord("⇧⌘D") { Task { let e = await store.action(["doctor"], host: host); store.sheet = .checks(e.data(as: CheckReport.self)?.checks ?? []) } }
        .onChord("⌥⌘⌫") { store.perform(["reap"], host: host) }
        .onChord("⌥⌘E") { store.sheet = .evacuate(host) }
        .contextMenu {
            PanelMenuItems(items: menuHead)
            Menu("Move to") { PanelMenuItems(items: moveItems) }.disabled(!unit.isDraggable)
            PanelMenuItems(items: menuTail)
        }
        .popover(isPresented: $movePicker, arrowEdge: .trailing) { AMenu(items: moveItems) { movePicker = false } }
        .popover(isPresented: $details, arrowEdge: .trailing) { PanelUnitDetails(host: host, unit: unit) }
        .onChange(of: details) { _, open in if KeyRouter.debug { NSLog("Airship keys: details %@ %@", id, open ? "open" : "closed") } }
        .onDrag {
            guard unit.isDraggable else { return NSItemProvider() }
            store.beginDrag(source); return NSItemProvider(object: source.payload as NSString)
        }
        .onDisappear { armTask?.cancel(); hoverDetails?.cancel() }
    }

    private var secondary: String? {
        if let armed { return "\(armed == "stop" ? "Stop" : "Close") \(unit.displayName)?  ⏎ confirm · esc cancel" }
        return unit.reason ?? unit.last_message
    }
    private var age: String? {
        guard let since = unit.since, ["working", "idle", "asked", "starting", "refreshing"].contains(unit.activity ?? "") else { return nil }
        let s = Fmt.elapsed(since: since)
        return s.isEmpty ? nil : s
    }
    private var chips: [AChipRow.Item] {
        // Framework chips of ok or neutral tone fold into the tooltip (see `foldedChips`); decided by tone only.
        var items = (unit.framework?.chips ?? []).filter { ![.ok, .neutral].contains(Tone($0.tone)) }.compactMap { c in c.text.map { AChipRow.Item($0, tone: Tone(c.tone), hint: c.hint, url: c.url.flatMap(URL.init(string:))) } }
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
    private var foldedChips: [String] {
        (unit.framework?.chips ?? []).filter { [.ok, .neutral].contains(Tone($0.tone)) }.compactMap(\.text)
    }
    private var tooltip: String {
        let specs = [unit.runtime.map { $0 == "codex" ? "Codex" : $0 == "claude" ? "Claude" : $0 }, unit.model, unit.effort, unit.ctx_limit.map { "ctx \(Fmt.tokens($0))" }].compactMap { $0 }
        var lines = [ActivityInfo(unit.activity, reason: unit.reason, since: unit.since, runtime: nil).tooltip.components(separatedBy: "\n").first ?? ""]
        if !specs.isEmpty { lines.append(specs.joined(separator: " · ")) }
        lines.append(contentsOf: foldedChips)
        lines.append("Details  Space")
        return lines.joined(separator: "\n")
    }

    private var menuHead: [AMenuItem] {
        var items = [AMenuItem("Open terminal", key: Shortcuts.key(.openTerminal)) { store.openTerminal(host, unit.displayName) },
                     AMenuItem("Send message…", key: Shortcuts.key(.sendMessage)) { store.sheet = .send(host, unit) },
                     AMenuItem("Details", key: Shortcuts.key(.details)) { details = true },
                     AMenuItem("Model & context…", key: Shortcuts.key(.modelContext)) { store.sheet = .models(host, unit) }]
        if unit.caps?.refresh == true {
            items.append(AMenuItem("Refresh context", key: Shortcuts.key(.refreshContext)) { store.perform(["refresh", unit.displayName], host: host) })
            items.append(AMenuItem("Auto nudges", key: Shortcuts.key(.autoNudges), checked: unit.auto == true) { toggleAuto() })
        }
        items.append(AMenuItem("Restart", key: Shortcuts.key(.restart)) { store.perform(["restart", unit.displayName], host: host) })
        items.append(AMenuItem("Rename…", key: Shortcuts.key(.rename)) { store.sheet = .rename(host, unit) })
        return items
    }
    private var menuTail: [AMenuItem] {
        var items: [AMenuItem] = []
        if let id = unit.move?.id { items.append(AMenuItem("Move details", id: "move-details") { store.sheet = .details(id) }) }
        items.append(AMenuItem("Copy name", key: Shortcuts.key(.copyName)) { copyText("\(host):\(unit.displayName)") })
        items.append(AMenuItem("Stop", key: Shortcuts.key(.stop), destructive: true, separatorBefore: true) { arm("stop") })
        items.append(AMenuItem("Close to history", key: Shortcuts.key(.closeToHistory), destructive: true) { arm("close") })
        return items
    }
    private var moveItems: [AMenuItem] {
        store.hosts.filter { $0 != host }.map { h in AMenuItem(store.label(h), id: h) { store.sheet = .move(PendingMove(source: source, to: h)) } }
    }

    private func toggleAuto() { store.perform(["auto", unit.displayName, unit.auto == true ? "off" : "on"], host: host) }
    private func arm(_ verb: String) {
        withAnimation(Motion.fast) { armed = verb }
        selection.id = id
        armTask?.cancel()
        armTask = Task { try? await Task.sleep(for: .seconds(Motion.arm)); if !Task.isCancelled { disarm() } }
    }
    private func disarm() { armTask?.cancel(); withAnimation(Motion.fast) { armed = nil } }
    private func fire() {
        guard let verb = armed else { return }
        disarm()
        store.perform([verb, unit.displayName], host: host)
    }
}

/// The unit details popover (§6.5): activity, runtime · model · effort · context, session id (click copies),
/// started, folder, and every chip.
struct PanelUnitDetails: View {
    @Environment(AirshipStore.self) var store
    let host: String
    let unit: Unit
    @State private var copied = false
    var body: some View {
        let info = ActivityInfo(unit.activity, reason: unit.reason, since: unit.since, runtime: unit.runtime)
        APopoverBody {
            VStack(alignment: .leading, spacing: Space.x6) {
                Text(unit.displayName).textStyle(.bodyMedium).foregroundStyle(P.text)
                Text(info.tooltip).textStyle(.small).foregroundStyle(P.text2).fixedSize(horizontal: false, vertical: true)
                let specs = [unit.runtime.map { $0 == "codex" ? "Codex" : $0 == "claude" ? "Claude" : $0 }, unit.model, unit.effort, unit.ctx_limit.map { l in (unit.ctx_tokens.map { "\(Fmt.tokens($0)) of " } ?? "") + Fmt.tokens(l) }].compactMap { $0 }
                if !specs.isEmpty { Text(specs.joined(separator: " · ")).textStyle(.caption).foregroundStyle(P.text2).lineLimit(2) }
                if let session = unit.session_id {
                    HStack(spacing: Space.x6) {
                        Text(session).textStyle(.monoCaption).foregroundStyle(P.text3).lineLimit(1).truncationMode(.middle)
                        AButton(copied ? "Copied" : "Copy", kind: .link, size: .sm) { copyText(session); copied = true }
                    }
                }
                if let started = unit.started { Text("started \(Fmt.elapsed(since: started)) ago").textStyle(.caption).foregroundStyle(P.text3) }
                if let dir = unit.dir { Text(dir).textStyle(.monoCaption).foregroundStyle(P.text3).lineLimit(1).truncationMode(.middle) }
                let chips = unit.framework?.chips ?? []
                if !chips.isEmpty { AChipRow(items: chips.compactMap { c in c.text.map { AChipRow.Item($0, tone: Tone(c.tone), hint: c.hint, url: c.url.flatMap(URL.init(string:))) } }, limit: 6) }
            }
        }
    }
}
