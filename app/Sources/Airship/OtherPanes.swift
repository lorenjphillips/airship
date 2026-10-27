import SwiftUI

/// "Other panes · 3" under a host (system.md §6.6): tmux panes Airship does not manage. Rows attach on ⏎,
/// adopt on ⌘⏎, and carry `adoptable.reason` as the tooltip of a disabled menu item.
struct OtherPanes: View {
    @Environment(AirshipStore.self) var store
    let host: String
    @Environment(PanelSelection.self) private var selection
    @State private var open = false
    var body: some View {
        let frame = store.frames[host]
        let panes = (frame?.other ?? []).filter { store.matchesFilter($0.title) }
        if !panes.isEmpty {
            let truncated = frame?.truncated == true || frame?.tmux?.truncated == true
            ADisclosure(truncated ? "Other panes · \(panes.count) shown" : "Other panes", count: truncated ? nil : panes.count, isExpanded: $open) {
                ForEach(panes, id: \.paneRef) { pane in PaneRow(host: host, pane: pane) }
            }
            .onAppear { if store.filterActive { open = true }; revealSelection() }
            .onChange(of: selection.id) { revealSelection() }
            .onChange(of: ShellState.shared.filterText) { if store.filterActive { open = true } }
        }
    }
    private func revealSelection() {
        if case .pane(let h, _)? = selection.id.flatMap(RowID.init(key:)), h == host { open = true }
    }
}

struct PaneRow: View {
    @Environment(AirshipStore.self) var store
    @Environment(PanelSelection.self) private var selection
    @Environment(\.panelWidth) private var width
    let host: String
    let pane: OtherPane
    @State private var movePicker = false
    @State private var details = false
    @State private var more = false
    @FocusState private var focused: Bool

    private var id: String { RowID.pane(host: host, ref: pane.paneRef).key }
    private var canMove: Bool { pane.runtime != nil }

    var body: some View {
        ARow(title: pane.title, selected: selection.id == id, stale: store.isStale(host), action: { selection.id = id; attach() }) {
            StatusGlyph(info: ActivityInfo(pane.activity, reason: pane.activity_reason, since: pane.activity_since, runtime: pane.runtime, staleNote: store.isStale(host) ? "Host not reporting" : nil))
        } trailing: {
            HStack(spacing: Space.controlGap) {
                if let line = pane.last_line, !line.isEmpty {
                    Text(line).textStyle(.monoCaption).foregroundStyle(P.text3).lineLimit(1).truncationMode(.tail)
                        .frame(maxWidth: width / 3, alignment: .trailing).help(line)
                }
                AIconButton(.more, help: "Actions") { more = true }
                    .popover(isPresented: $more, arrowEdge: .bottom) { AMenu(items: menu) { more = false } }
            }
            .padding(.vertical, -Space.x2)
        }
        .id(id)
        .reveal(when: selection.id == id ? selection.revealKey : nil, id: id)
        .padding(.leading, -Space.textEdge)
        .focusable().focused($focused).focusEffectDisabled()
        .reportsRowFocus(focused, id: id)
        .onChange(of: focused) { _, f in if f { selection.id = id } }
        .onChange(of: selection.id) { _, v in focused = v == id }
        .onChange(of: ShellState.shared.detailsRequest) { _, value in
            if value?.key == id { ShellState.shared.detailsRequest = nil; details = true }
        }
        .panelRowKeys()
        .onChord("⏎") { attach() }
        .onChord("⌘⏎") { if pane.adoptable?.in_place == true { adopt() } }
        .onChord("⇧⌘⏎") { if pane.adoptable?.reparent == true { store.sheet = .adopt(host, pane) } }
        .onChord("⇧⌘M") { if canMove { movePicker = true } }
        .onChord("Space") { details.toggle() }
        .onChord("⌘I") { details.toggle() }
        .contextMenu { PanelMenuItems(items: menu) }
        .popover(isPresented: $movePicker, arrowEdge: .trailing) { AMenu(items: moveItems) { movePicker = false } }
        .popover(isPresented: $details, arrowEdge: .trailing) { detailsBody }
        .onDrag {
            guard canMove else { return NSItemProvider() }
            let source = MoveSource(host: host, name: pane.paneRef); store.beginDrag(source); return NSItemProvider(object: source.payload as NSString)
        }
    }

    private var menu: [AMenuItem] {
        [AMenuItem("Attach", key: "⏎") { attach() },
         AMenuItem("Adopt", key: "⌘⏎", disabledReason: pane.adoptable?.in_place == true ? nil : (pane.adoptable?.reason ?? "Not adoptable in place")) { adopt() },
         AMenuItem("Adopt as orchestrator…", key: "⇧⌘⏎", disabledReason: pane.adoptable?.reparent == true ? nil : (pane.adoptable?.reason ?? "Not adoptable")) { store.sheet = .adopt(host, pane) },
         AMenuItem("Move to…", key: "⇧⌘M", disabledReason: canMove ? nil : "Only agent panes move") { movePicker = true },
         AMenuItem("Details", key: "Space") { details = true }]
    }
    private var moveItems: [AMenuItem] {
        store.hosts.filter { $0 != host }.map { h in AMenuItem(store.label(h), id: h) { store.sheet = .move(PendingMove(source: MoveSource(host: host, name: pane.paneRef), to: h)) } }
    }
    private var detailsBody: some View {
        APopoverBody {
            VStack(alignment: .leading, spacing: Space.x6) {
                Text(pane.title).textStyle(.bodyMedium).foregroundStyle(P.text)
                Text(ActivityInfo(pane.activity, reason: pane.activity_reason, since: pane.activity_since, runtime: pane.runtime).tooltip).textStyle(.small).foregroundStyle(P.text2)
                if let c = pane.command { Text(c).textStyle(.monoCaption).foregroundStyle(P.text2).lineLimit(2) }
                if let cwd = pane.cwd { Text(cwd).textStyle(.monoCaption).foregroundStyle(P.text3).lineLimit(1).truncationMode(.middle) }
                Text(pane.paneRef).textStyle(.monoCaption).foregroundStyle(P.text3)
                if let reason = pane.adoptable?.reason { Text(reason).textStyle(.caption).foregroundStyle(P.text2) }
            }
        }
    }
    private func attach() { store.openTerminal(host, pane.paneRef) }
    private func adopt() { store.perform(["adopt", pane.paneRef, "--in-place"], host: host) }
}

/// "Adopt as orchestrator" (§6.8): one line, the name, the host's permission line, "Adopt at idle" ⌘⏎.
struct AdoptSheet: View {
    @Environment(AirshipStore.self) var store
    @Environment(\.dismiss) var dismiss
    let host: String
    let pane: OtherPane
    @State private var name = ""
    @State private var error: Envelope?
    var body: some View {
        ASheet("Adopt as orchestrator", subtitle: "\(pane.title) · \(store.label(host))", width: .narrow, onCancel: { dismiss() }) {
            HStack(spacing: Space.x4) {
                Text("Restarts this agent inside Airship at its next idle").textStyle(.small).foregroundStyle(P.text2)
                Info("Same conversation · anything typed but not sent stays put", size: .sm)
            }
            AField("Name", text: $name, placeholder: "planner", onSubmit: adopt)
            HStack(spacing: Space.x6) {
                Text("Runs on \(store.label(host))").textStyle(.small).foregroundStyle(P.text2)
                PermissionMark(store.permissions(host)?.mode)
            }
            if let error { ErrorBlock(message: error.error?.message ?? "Adopt failed", hint: error.error?.hint, command: "airship " + Shell.join(CLIArgs.full(argv, host: host))) }
        } footer: {
            ASheetActions(primary: "Adopt at idle", disabled: name.isEmpty, disabledReason: "Give it a name first", onCancel: { dismiss() }, onPrimary: adopt)
        }
    }
    private var argv: [String] { ["adopt", pane.paneRef, "--reparent", "--role", "orchestrator", "--as", name, "--wait", "14400"] }
    private func adopt() {
        guard !name.isEmpty else { return }
        let e = store.detach(argv, host: host)
        if e.succeeded { dismiss() } else { error = e }
    }
}

/// "Send to planner" (⌘⏎ sends, ⏎ is a newline) and "Rename planner" (field prefilled) (§6.8).
struct UnitTextSheet: View {
    @Environment(AirshipStore.self) var store
    @Environment(\.dismiss) var dismiss
    let host: String
    let unit: Unit
    let rename: Bool
    @State private var text = ""
    @State private var busy = false
    @State private var error: Envelope?
    var body: some View {
        ASheet(rename ? "Rename \(unit.displayName)" : "Send to \(unit.displayName)", subtitle: store.label(host), width: .narrow, busy: busy, onCancel: { dismiss() }) {
            // The prefilled name opens selected, so typing replaces it (§6.8).
            if rename { AField("Name", text: $text, placeholder: unit.displayName, selectAllOnFocus: true, autofocus: true, onSubmit: submit) }
            else { ATextArea("Message", text: $text, placeholder: "What should it do next?", lines: 3...8) }
            if let error { ErrorBlock(message: error.error?.message ?? "Rename failed", hint: error.error?.hint, command: "airship " + Shell.join(CLIArgs.full(["rename", unit.displayName, text], host: host))) }
        } footer: {
            // ⌘⏎ is never a no-op: renaming to the current name stays disabled (§6.8).
            ASheetActions(primary: rename ? "Rename" : "Send", disabled: text.isEmpty || busy || sameName, loading: busy,
                          disabledReason: sameName ? "Same name" : rename ? "Type the new name" : "Type a message", onCancel: { dismiss() }, onPrimary: submit)
        }
        .onAppear { if rename { text = unit.displayName } }
    }
    private var sameName: Bool { rename && text == unit.displayName }
    private func submit() {
        guard !text.isEmpty, !busy, !sameName else { return }
        busy = true
        Task {
            if rename {
                let e = await store.action(["rename", unit.displayName, text], host: host)
                busy = false
                if e.succeeded { dismiss() } else { error = e }
            } else {
                await store.send(host: host, unit: unit.displayName, text: text)
                busy = false; dismiss()
            }
        }
    }
}
