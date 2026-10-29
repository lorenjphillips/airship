import SwiftUI
import AppKit

// MARK: ⌘/ reference

/// The keyboard reference (§6.8): a filter field, the table grouped by scope in two columns, then the status
/// legend. Generated from `Shortcuts.all`, so it cannot disagree with the menus.
struct ShortcutsSheet: View {
    @Environment(\.dismiss) private var dismiss
    @State private var filter = ""
    var initialFilter = ""
    /// The body's width; below `oneColumnBelow` the groups stack in one column (a sheet clamped to a narrow window).
    @State private var bodyWidth: CGFloat = 520
    private static let oneColumnBelow: CGFloat = 720
    private static let capColumn: CGFloat = 120
    @State private var atBottom = true
    @State private var contentHeight: CGFloat = 0
    @Environment(\.sheetPresenterHeight) private var presenterHeight

    private struct Group: Identifiable { let id: String; let rows: [Shortcut] }

    private var groups: [Group] {
        let q = filter.trimmingCharacters(in: .whitespaces).lowercased()
        func rows(_ list: [Shortcut]) -> [Shortcut] {
            list.filter { !$0.reference && ($0.chord != nil || $0.id == .removeHost) }
                .filter { q.isEmpty || $0.scope.title.lowercased().contains(q) || (q == "conversation" && ([.chatMode, .focusComposer].contains($0.id) || $0.scope == .slash)) || $0.title.lowercased().contains(q) || $0.keys.joined().lowercased().contains(q) }
        }
        // Small groups balance into two columns without a header ever losing its rows at the fold.
        let navigate: [ShortcutID] = [.filter, .focusList, .focusTerminal, .nextUnit, .previousUnit, .unitN, .hostN, .selectDown, .selectUp, .selectFirst, .selectLast, .cardContext]
        let terminal: [ShortcutID] = [.toggleTerminal, .reconnect, .fontBigger, .fontSmaller, .fontReset]
        let sections: [(String, [Shortcut])] = [
            ("Conversation", [.focusComposer, .chatMode].map(Shortcuts.find) + Shortcuts.scope(.chat) + Shortcuts.scope(.slash)),
            ("General", Shortcuts.all.filter { ($0.scope == .global || $0.menu == .edit) && !$0.system && [.go, .help, .app, .view, .edit, .none].contains($0.menu) && !navigate.contains($0.id) && !terminal.contains($0.id) }),
            ("Navigate", navigate.map(Shortcuts.find)),
            ("Create", Shortcuts.menu(.file)),
            ("Unit", Shortcuts.menu(.unit)),
            ("Host", Shortcuts.menu(.host)),
            ("Panes · history · moves", Shortcuts.scope(.rows)),
            ("Needs you", Shortcuts.menu(.needsYou) + [Shortcuts.find(.chooseOption)]),
            ("Dialog choices", Shortcuts.scope(.dialog)),
            ("Terminal", Shortcuts.scope(.terminal) + terminal.map(Shortcuts.find)),
            ("Sheets", Shortcuts.scope(.sheet)),
            ("Palette", Shortcuts.scope(.palette)),
            ("Explorer", Shortcuts.scope(.explorer)),
            ("Settings", Shortcuts.scope(.settings)),
            ("Controls", Shortcuts.scope(.controls)),
            ("Tour", Shortcuts.scope(.tour)),
            ("System", Shortcuts.all.filter(\.system)),
        ]
        var seen: Set<ShortcutID> = []
        return sections.compactMap { name, list in
            let unique = rows(list).filter { seen.insert($0.id).inserted }
            return unique.isEmpty ? nil : Group(id: name, rows: unique)
        }
    }

    var body: some View {
        ASheet("Keyboard shortcuts", width: .wide,
               info: "Shortcuts apply to the named surface. Stop and Close to History act immediately. Their toast offers Restart or Bring back with ⌘Z for 30 seconds. Find actions in menus, visible keycaps or Search (⌘K). Stop/Close toast undo takes priority over editor undo while visible; dismiss the toast to restore editor undo. Other text editing keeps its keys. In Terminal, app navigation uses ⌘; other keys pass to the runtime. Approval digits work only outside text fields. Tab reaches controls; Space activates them. ⌘. cancels and passes through in Terminal.",
               onCancel: { dismiss() }) {
            AField(text: $filter, placeholder: "Filter", leading: .search, clearable: true)
                .onGeometryChange(for: CGFloat.self) { $0.size.width } action: { bodyWidth = $0 }
            let gs = groups
            // The sheet's own scroller would clip mid-row without a fade; scroll here with one instead.
            let limit = max(160, (presenterHeight ?? 760) - 80 - 56 - 52 - 2 - 2 * Space.sheetPad - 28 - Space.formGap)
            ScrollView {
                VStack(alignment: .leading, spacing: Space.x16) {
                    if gs.isEmpty {
                        Text("No matches").textStyle(.small).foregroundStyle(P.text3).frame(maxWidth: .infinity, minHeight: 80, alignment: .center)
                    } else if bodyWidth < Self.oneColumnBelow {
                        column(gs)
                    } else {
                        let (left, right) = balanced(gs)
                        HStack(alignment: .top, spacing: Space.x24) {
                            column(left)
                            column(right)
                        }
                    }
                    if filter.isEmpty { legend }
                }
                .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { contentHeight = $0 }
            }
            .frame(height: contentHeight > 0 ? min(contentHeight, limit) : limit)
            .onScrollGeometryChange(for: Bool.self) { g in g.contentOffset.y + g.containerSize.height >= g.contentSize.height - 1 } action: { _, v in atBottom = v }
            .overlay(alignment: .bottom) {
                LinearGradient(colors: [P.canvas.opacity(0), P.canvas], startPoint: .top, endPoint: .bottom)
                    .frame(height: 16).allowsHitTesting(false).opacity(atBottom ? 0 : 1)
            }
        } footer: {
            Spacer(minLength: 0)
            AButton("Done", kind: .primary, key: Shortcuts.key(.sheetCancel)) { dismiss() }
        }.onAppear { filter = initialFilter }
    }

    /// Splits the groups in order, whole, at the boundary that makes the taller column shortest; a header is
    /// never separated from its rows.
    private func balanced(_ gs: [Group]) -> ([Group], [Group]) {
        func height(_ list: ArraySlice<Group>) -> Int { list.reduce(0) { $0 + $1.rows.count + 2 } }
        var best = gs.count, bestHeight = Int.max
        for split in 0...gs.count {
            let h = max(height(gs[..<split]), height(gs[split...]))
            if h < bestHeight { best = split; bestHeight = h }
        }
        return (Array(gs[..<best]), Array(gs[best...]))
    }

    private func column(_ gs: [Group]) -> some View {
        VStack(alignment: .leading, spacing: Space.x16) {
            ForEach(gs) { g in
                VStack(alignment: .leading, spacing: 0) {
                    Text(g.id).textStyle(.micro).foregroundStyle(P.text3).frame(height: Space.groupH)
                    ForEach(g.rows) { sc in
                        HStack(spacing: Space.x8) {
                            Text(sc.title).textStyle(.small).foregroundStyle(sc.destructive ? P.badFg : sc.system ? P.text2 : P.text).lineLimit(1).truncationMode(.tail)
                            Spacer(minLength: Space.x8)
                            SwiftUI.Group { if sc.keys.isEmpty { Text("menu only").textStyle(.caption).foregroundStyle(P.text3) } else { KeyCaps(keys: sc.keys) } }
                                .frame(width: Self.capColumn, alignment: .trailing)
                        }
                        .frame(height: 28)
                    }
                }
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private var legend: some View {
        VStack(alignment: .leading, spacing: 0) {
            Text("Status").textStyle(.micro).foregroundStyle(P.text3).frame(height: Space.groupH)
            ForEach(Activity.allCases) { a in legendRow(ActivityInfo(activity: a), a.title, a.meaning) }
            legendRow(ActivityInfo(activity: .working, staleNote: ""), "Host not reporting", "The last known state, frozen; nothing spins on stale data")
        }

    }
    private func legendRow(_ info: ActivityInfo, _ title: String, _ meaning: String) -> some View {
        HStack(alignment: .top, spacing: Space.x8) {
            StatusGlyph(info: info).frame(width: 16, height: 16).padding(.top, 1)
            Text(title).textStyle(.small).foregroundStyle(P.text).lineLimit(1).frame(width: 136, alignment: .leading)
            Text(meaning).textStyle(.caption).foregroundStyle(P.text2).lineLimit(2).fixedSize(horizontal: false, vertical: true)
        }
        .padding(.vertical, Space.x4)
    }
}
