import SwiftUI

/// An invisible, zero-size key binding for a sheet-scoped shortcut (⌘1–3 for a segmented control, ⌘R for
/// "Check again", ⌘1–6 for Settings panes). It is a `Button` only so SwiftUI routes the key; it never draws.
struct ShortcutKey: View {
    let key: KeyEquivalent
    var modifiers: EventModifiers = .command
    let action: () -> Void
    init(_ key: KeyEquivalent, modifiers: EventModifiers = .command, action: @escaping () -> Void) {
        self.key = key; self.modifiers = modifiers; self.action = action
    }
    var body: some View {
        Button(action: action) { Color.clear }
            .buttonStyle(.plain)
            .keyboardShortcut(key, modifiers: modifiers)
            .frame(width: 0, height: 0).opacity(0)
            .accessibilityHidden(true)
    }
}
