import SwiftUI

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
    func onChord(_ cap: String, _ action: @escaping () -> Void) -> some View {
        let chord = KeyChord(cap)
        return onKeyPress(phases: .down) { press in
            guard let chord, chord.matches(press) else { return .ignored }
            action(); return .handled
        }
    }

    @ViewBuilder func chord(_ cap: String?) -> some View {
        if let cap, let c = KeyChord(cap) { keyboardShortcut(c.shortcut) } else { self }
    }
}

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

    func matchesFilter(any texts: [String?]) -> Bool {
        guard filterActive else { return true }
        return texts.contains { $0.map(matchesFilter) ?? false }
    }
}

@MainActor @Observable final class PanelSelection {
    var id: String?
    var order: [String] = []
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
