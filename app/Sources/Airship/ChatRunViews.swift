import SwiftUI

struct ToolRunRow: View, Equatable {
    @Environment(AirshipStore.self) private var store
    @FocusState private var focused: Bool
    let run: ToolRun
    let open: Bool
    let live: Bool
    let onToggle: () -> Void

    static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.open == rhs.open && lhs.live == rhs.live && lhs.run.id == rhs.run.id && lhs.run.calls.elementsEqual(rhs.run.calls, by: ===)
    }

    var body: some View {
        let summary = run.summary(live: live)
        Button { store.chat.selectedToolID = run.id; onToggle() } label: {
            VStack(alignment: .leading, spacing: Space.x4) {
                HStack(spacing: 10) {
                    Image(systemName: "square.stack.3d.up").font(.appSystem(size: 12)).foregroundStyle(P.text3).frame(width: 16)
                    Text(summary.text).textStyle(.small).foregroundStyle(P.text2).multilineTextAlignment(.leading)
                        .fixedSize(horizontal: false, vertical: true)
                    Spacer(minLength: 4)
                    if summary.active { ASpinner(size: 10, color: P.text3) }
                    if summary.failed > 0 { Text("\(summary.failed) failed").textStyle(.caption).foregroundStyle(P.badFg).fixedSize() }
                    if summary.interrupted > 0 { Text("\(summary.interrupted) interrupted").textStyle(.caption).foregroundStyle(P.text3).fixedSize() }
                    if summary.unconfirmed > 0 { Text("\(summary.unconfirmed) unconfirmed").textStyle(.caption).foregroundStyle(P.text3).fixedSize() }
                    GlyphView(glyph: open ? .chevronDown : .chevronRight, size: .sm, color: P.text3)
                }
                if let running = summary.running {
                    Text(running).font(.appSystem(size: 11, design: .monospaced)).foregroundStyle(P.text3)
                        .lineLimit(1).truncationMode(.middle).padding(.leading, 26)
                }
            }.padding(.horizontal, 12).padding(.vertical, Space.x6).frame(minHeight: Space.scaled(32)).contentShape(Rectangle())
        }.buttonStyle(AChatToolStyle())
            .accessibilityLabel(label(summary)).accessibilityValue(open ? "Expanded" : "Collapsed")
            .focused($focused).focusEffectDisabled().focusRing(focused)
            .help(Shortcuts.help(summary.text + "; Space when focused", .toolToggle))
            .onChange(of: focused) { _, focused in
                ShellState.shared.chatToolFocused = focused
                if focused { store.chat.selectedToolID = run.id }
            }
            .onDisappear { if focused { ShellState.shared.chatToolFocused = false } }
            .background(P.surface, in: RoundedRectangle(cornerRadius: Radius.r3, style: .continuous)).stroked(P.border, radius: Radius.r3)
            .clipShape(RoundedRectangle(cornerRadius: Radius.r3, style: .continuous))
    }

    private func label(_ summary: ToolRun.Summary) -> String {
        [summary.text, summary.failed > 0 ? "\(summary.failed) failed" : nil,
         summary.interrupted > 0 ? "\(summary.interrupted) interrupted" : nil,
         summary.unconfirmed > 0 ? "\(summary.unconfirmed) unconfirmed" : nil,
         summary.running.map { "Running " + $0 }].compactMap { $0 }.joined(separator: " · ")
    }
}

struct ProgressNoteRow: View {
    let item: ChatItem
    let expanded: Bool
    let query: String
    let active: FeedMatch?
    let onToggle: () -> Void

    var body: some View {
        let text = item.event.text ?? "", folds = ProgressNote.folds(text)
        if !text.isEmpty {
            VStack(alignment: .leading, spacing: Space.x4) {
                MessageText(content: .markdown(item.markdown, MarkdownStyle(tone: "text2")), query: query, active: active,
                            lines: folds && !expanded && active == nil ? ProgressNote.previewLines : 0)
                if folds && active == nil { AButton(expanded ? "Show less" : "Show more", kind: .quiet, size: .sm, action: onToggle) }
            }
        }
    }
}
