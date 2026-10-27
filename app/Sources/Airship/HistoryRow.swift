import SwiftUI
import AppKit

// MARK: History row

/// A closed unit (§6.6): name, "closed 2h ago"; hover or selection reveals Resume ⏎ and Forget ⌘⌫.
struct HistoryRow: View {
    @Environment(AirshipStore.self) var store
    @Environment(PanelSelection.self) private var selection
    @Environment(\.panelWidth) private var width
    let host: String
    let entry: HistoryEntry
    @State private var hover = false
    @State private var forgetArmed = false
    @State private var armTask: Task<Void, Never>?
    @FocusState private var focused: Bool

    private var id: String { RowID.history(host: host, id: entry.id ?? entry.name ?? "").key }

    var body: some View {
        let selected = selection.id == id
        let closed = entry.closed.map { "closed \(Fmt.elapsed(since: $0)) ago" } ?? entry.last_line
        ARow(title: entry.name ?? entry.id ?? "Session", selected: selected, action: { selection.id = id; forgetArmed ? forget() : resume() }) {
            ADot(color: entry.failed ? P.badDot : P.text4)
        } trailing: {
            HStack(spacing: Space.controlGap) {
                if let meta = forgetArmed ? "Forget this session?  ⏎ confirm · esc cancel" : closed {
                    Text(meta).textStyle(.caption).foregroundStyle(forgetArmed ? P.badFg : P.text3).lineLimit(1).truncationMode(.tail)
                        .frame(maxWidth: width / (hover || selected ? 6 : 3), alignment: .trailing).help(meta)
                }
                if hover || selected {
                    AButton("Resume", kind: .secondary, size: .sm, help: entry.isResumable ? "Resume  ⏎" : "Not resumable") { resume() }.disabled(!entry.isResumable)
                    AButton("Forget", kind: forgetArmed ? .destructiveFilled : .destructive, size: .sm, help: forgetArmed ? "Press again to confirm · ⎋ cancels" : "Forget  ⌘⌫") { forgetArmed ? forget() : arm() }
                }
            }
            .padding(.vertical, -Space.x2)
        }
        .id(id)
        .reveal(when: selection.id == id ? selection.revealKey : nil, id: id)
        .padding(.leading, -Space.textEdge)
        .onHover { hover = $0 }
        .focusable().focused($focused).focusEffectDisabled()
        .reportsRowFocus(focused, id: id)
        .onChange(of: focused) { _, f in if f { selection.id = id } }
        .onChange(of: selection.id) { _, v in focused = v == id }
        .panelRowKeys()
        .onChord("⏎") { forgetArmed ? forget() : resume() }
        .onChord("⌘⌫") { forgetArmed ? forget() : arm() }
        .onChord("⎋") { if forgetArmed { disarm() } else { selection.id = nil } }
        .onChord("⌘.") { if forgetArmed { disarm() } else { selection.id = nil } }
        .contextMenu {
            PanelMenuItems(items: [AMenuItem("Resume", key: "⏎", disabledReason: entry.isResumable ? nil : "Not resumable") { resume() },
                                   AMenuItem("Forget", key: "⌘⌫", destructive: true, separatorBefore: true) { arm() }])
        }
        .onDisappear { armTask?.cancel() }
    }

    private func resume() {
        guard entry.isResumable, let id = entry.id else { return }
        Task { let e = await store.action(["history", "resume", id], host: host); if e.succeeded { store.openTerminal(host, e.data?["unit"]?["name"]?.string ?? entry.name ?? id) } }
    }
    private func arm() {
        withAnimation(Motion.fast) { forgetArmed = true }
        selection.id = id
        armTask?.cancel()
        armTask = Task { try? await Task.sleep(for: .seconds(Motion.arm)); if !Task.isCancelled { disarm() } }
    }
    private func disarm() { armTask?.cancel(); withAnimation(Motion.fast) { forgetArmed = false } }
    private func forget() { disarm(); if let id = entry.id { store.perform(["history", "forget", id], host: host) } }
}
