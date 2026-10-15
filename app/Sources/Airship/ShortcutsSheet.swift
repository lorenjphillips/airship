import SwiftUI
import AppKit

// MARK: ⌘/ reference

/// The keyboard reference (§6.8): a filter field, the table grouped by scope in two columns, then the status
/// legend. Generated from `Shortcuts.all`, so it cannot disagree with the menus.
struct ShortcutsSheet: View {
    @Environment(\.dismiss) private var dismiss
    @State private var filter = ""
    /// The body's width; below `oneColumnBelow` the groups stack in one column (a sheet clamped to a narrow window).
    @State private var bodyWidth: CGFloat = 520
    private static let oneColumnBelow: CGFloat = 440

    private struct Group: Identifiable { let id: String; let rows: [Shortcut] }

    private var groups: [Group] {
        let q = filter.trimmingCharacters(in: .whitespaces).lowercased()
        func rows(_ list: [Shortcut]) -> [Shortcut] {
            list.filter { !$0.reference && ($0.chord != nil || $0.id == .removeHost) }
                .filter { q.isEmpty || $0.title.lowercased().contains(q) || $0.keys.joined().lowercased().contains(q) }
        }
        // Small groups balance into two columns without a header ever losing its rows at the fold.
        let navigate: [ShortcutID] = [.filter, .focusList, .focusTerminal, .nextUnit, .previousUnit, .unitN, .hostN, .selectDown, .selectUp, .selectFirst, .selectLast, .cardContext]
        let terminal: [ShortcutID] = [.toggleTerminal, .reconnect, .fontBigger, .fontSmaller, .fontReset]
        let sections: [(String, [Shortcut])] = [
            ("General", Shortcuts.all.filter { ($0.scope == .global || $0.menu == .edit) && !$0.system && [.go, .help, .app, .view, .edit, .none].contains($0.menu) && !navigate.contains($0.id) && !terminal.contains($0.id) }),
            ("Navigate", navigate.map(Shortcuts.find)),
            ("Create", Shortcuts.menu(.file)),
            ("Unit", Shortcuts.menu(.unit)),
            ("Host", Shortcuts.menu(.host)),
            ("Panes · history · moves", Shortcuts.scope(.rows)),
            ("Needs you", Shortcuts.menu(.needsYou) + [Shortcuts.find(.chooseOption)]),
            ("Terminal", Shortcuts.scope(.terminal) + terminal.map(Shortcuts.find)),
            ("Sheets", Shortcuts.scope(.sheet)),
            ("Palette", Shortcuts.scope(.palette)),
            ("Settings", Shortcuts.scope(.settings)),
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
               info: "Every ⌘ chord here is also in a menu and the ⌘K palette. Keys macOS owns (⌘., ⌘Space, ⌘Tab, ⌃⌘F, ⌥⌘T, ⌘Q, ⌘H, ⌘M, ⇧⌘3/4/5) and text-editing keys (⌘J, ⌥⌘C, ⌘A/Z/X/C/V…) are never bound; ⌘. only ever cancels, and list keys such as ⌘⌫ and ⌘C stay with a text field while one has focus.",
               onCancel: { dismiss() }) {
            AField(text: $filter, placeholder: "Filter", leading: .search, clearable: true)
                .onGeometryChange(for: CGFloat.self) { $0.size.width } action: { bodyWidth = $0 }
            let gs = groups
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
        } footer: {
            Spacer(minLength: 0)
            AButton("Done", kind: .primary, key: "⎋") { dismiss() }
        }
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
                            if sc.keys.isEmpty { Text("menu").textStyle(.caption).foregroundStyle(P.text3) } else { KeyCaps(keys: sc.keys) }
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
        .padding(.top, Space.x8)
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
