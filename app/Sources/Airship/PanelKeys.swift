import SwiftUI

/// One chord written the way its key cap reads ("⌥⌘P", "⌘⏎", "⇧⌘A", "Space"), parsed once into a SwiftUI
/// `KeyboardShortcut` (menus) and a `KeyPress` matcher (focus-scoped handlers), so the cap a tooltip or
/// palette row shows and the key that fires cannot disagree (system.md §8.1).
struct KeyChord: Equatable {
    let cap: String
    let key: KeyEquivalent
    let modifiers: EventModifiers

    init?(_ cap: String) {
        var mods: EventModifiers = []
        var rest = Substring(cap)
        loop: while let c = rest.first {
            switch c {
            case "⌃": mods.insert(.control)
            case "⌥": mods.insert(.option)
            case "⇧": mods.insert(.shift)
            case "⌘": mods.insert(.command)
            default: break loop
            }
            rest = rest.dropFirst()
        }
        let special: [String: KeyEquivalent] = ["⏎": .return, "⎋": .escape, "⌫": .delete, "↑": .upArrow, "↓": .downArrow, "←": .leftArrow, "→": .rightArrow, "Space": .space, "Tab": .tab]
        if let k = special[String(rest)] { key = k }
        else if rest.count == 1, let ch = rest.first { key = KeyEquivalent(Character(String(ch).lowercased())) }
        else { return nil }
        modifiers = mods
        self.cap = cap
    }

    var shortcut: KeyboardShortcut { KeyboardShortcut(key, modifiers: modifiers) }

    func matches(_ press: KeyPress) -> Bool {
        guard press.modifiers.intersection([.command, .option, .shift, .control]) == modifiers else { return false }
        if press.key == key { return true }
        return String(press.key.character).lowercased() == String(key.character).lowercased()
    }
}

extension View {
    /// Runs `action` when the chord is pressed while this view or a descendant has focus. Nothing routes while a
    /// text field is first responder, because the field consumes its own keys first (§8.1 rule 4).
    func onChord(_ cap: String, _ action: @escaping () -> Void) -> some View {
        let chord = KeyChord(cap)
        return onKeyPress(phases: .down) { press in
            guard let chord, chord.matches(press) else { return .ignored }
            action(); return .handled
        }
    }

    /// A menu key equivalent from a cap; no-op for `nil` or an unparsable cap.
    @ViewBuilder func chord(_ cap: String?) -> some View {
        if let cap, let c = KeyChord(cap) { keyboardShortcut(c.shortcut) } else { self }
    }
}

/// Native context-menu entries built from the same `AMenuItem`s an `AMenu` popover shows, so the two surfaces
/// list identical actions and keys. A `checked` item is the system check-mark item (a `Toggle` inside a menu is
/// AppKit's own check mark, not a control style).
struct PanelMenuItems: View {
    let items: [AMenuItem]
    var body: some View {
        ForEach(items) { item in
            if let section = item.sectionTitle { Text(section) }
            if item.separatorBefore { Divider() }
            if item.checked {
                Toggle(isOn: Binding(get: { true }, set: { _ in item.action() })) { menuLabel(item) }
                    .chord(item.key)
                    .disabled(item.disabledReason != nil)
            } else {
                Button(role: item.destructive ? .destructive : nil) { item.action() } label: { menuLabel(item) }
                    .chord(item.key)
                    .disabled(item.disabledReason != nil)
            }
        }
    }
    @ViewBuilder private func menuLabel(_ item: AMenuItem) -> some View {
        if let display = item.modelDisplay {
            Label { Text(item.title) } icon: { ProviderLogo(brand: display.brand) }
                .help(display.help)
        } else { Text(item.title) }
    }

}

/// The sidebar search (⌘F, §8.2) over unit, pane and history names, Needs-you items and move rows; an empty
/// field matches everything, so the first screenful after typing is all matches.
extension AirshipStore {
    var filterActive: Bool { !ShellState.shared.filterText.trimmingCharacters(in: .whitespaces).isEmpty }
    func matchesFilter(_ name: String) -> Bool {
        guard filterActive else { return true }
        return name.localizedCaseInsensitiveContains(ShellState.shared.filterText.trimmingCharacters(in: .whitespaces))
    }
    func hostMatchesFilter(_ host: String) -> Bool {
        let frame = frames[host]
        return (frame?.units ?? []).contains { matchesFilter($0.displayName) }
            || (frame?.other ?? []).contains { matchesFilter($0.title) }
    }

    /// True when any of the texts matches (a decision's question, asker or host).
    func matchesFilter(any texts: [String?]) -> Bool {
        guard filterActive else { return true }
        return texts.contains { $0.map(matchesFilter) ?? false }
    }
}

/// The selection (§10 "selection model"): one id over the sidebar's pages, units and panes, owned by
/// `ShellState.shared.panel` so the router, the menu bar and the sidebar share it. `order` holds the unit and
/// pane rows in visual order; ↑ ↓ ⌘↑ ⌘↓ move through it, ⎋ clears it. Ids are `RowID.key` strings.
@MainActor @Observable final class PanelSelection {
    var id: String?
    var order: [String] = []
    /// Every live list registers its scroll proxy; multiple windows can share the selection.
    var scrollers: [UUID: (String) -> Void] = [:]
    var scroll: ((String) -> Void)? {
        scrollers.isEmpty ? nil : { [scrollers] id in scrollers.values.forEach { $0(id) } }
    }

    func move(_ delta: Int) {
        guard !order.isEmpty else { return }
        let i = id.flatMap { order.firstIndex(of: $0) }
        let j = i.map { min(max($0 + delta, 0), order.count - 1) } ?? (delta > 0 ? 0 : order.count - 1)
        select(order[j])
    }
    func first() { if let f = order.first { select(f) } }
    func last() { if let l = order.last { select(l) } }
    func select(_ target: String) {
        if KeyRouter.debug { NSLog("Airship keys: select %@ (scroll %@)", target, scroll == nil ? "unset" : "set") }
        id = target; scroll?(target)
    }
}
