import SwiftUI

/// A key cap (§3.13): `captionMedium` in a 16 pt box, `r1`, `inset` fill, 1px `border`, `text3`; `compact`
/// is the 14 pt cap of an `sm` button (toast actions, Copy, inline Send and Save).
/// Takes a display string such as "⌘K" or "⇧⌘⏎"; use `KeyCap.format` to build one in canonical order.
struct KeyCap: View {
    let keys: String
    var dim = false
    /// On a filled (`primary`, `destructiveFilled`) button: the label colour at 18 % as the fill, no border.
    var onFill: Color? = nil
    var compact = false
    init(_ keys: String, dim: Bool = false, onFill: Color? = nil, compact: Bool = false) { self.keys = keys; self.dim = dim; self.onFill = onFill; self.compact = compact }
    var body: some View {
        Text(KeyCap.display(keys)).textStyle(.captionMedium).foregroundStyle(onFill ?? P.text3)
            .padding(.horizontal, compact ? 3 : 4).frame(minWidth: Space.scaled(compact ? 14 : 16), minHeight: Space.scaled(compact ? 14 : 16))
            .background(onFill?.opacity(0.18) ?? P.inset, in: RoundedRectangle(cornerRadius: Radius.r1, style: .continuous))
            .stroked(onFill == nil ? P.border : .clear, radius: Radius.r1)
            .opacity(dim && onFill == nil ? 0.6 : 1)
            .fixedSize()
            .accessibilityLabel(KeyCap.spoken(keys))
    }

    /// The chord every "Copy" on a toast, error block or check row carries (§8.2); the keyboard table binds it.
    static var copyCommand: String { Shortcuts.key(.copyCommand)! }

    /// Modifier order ⌃ ⌥ ⇧ ⌘, then the key.
    static func format(control: Bool = false, option: Bool = false, shift: Bool = false, command: Bool = true, key: String) -> String {
        (control ? "⌃" : "") + (option ? "⌥" : "") + (shift ? "⇧" : "") + (command ? "⌘" : "") + key.uppercased()
    }

    /// Tooltip form: two spaces before the key, e.g. "Reconnect  ⌘R".
    static func help(_ label: String, _ keys: String?) -> String { keys.map { "\(display(label))  \(display($0))" } ?? display(label) }

    /// How a chord reads on screen: escape is written "esc" (U+238B renders as a circled arrow in SF Pro and
    /// reads as reload), space "Space", tab "Tab"; the symbols stay in the table and in the spoken form.
    static func display(_ keys: String) -> String {
        keys.replacingOccurrences(of: "⎋", with: "esc").replacingOccurrences(of: "␣", with: "Space").replacingOccurrences(of: "⇥", with: "Tab")
    }

    static func spoken(_ keys: String) -> String {
        let names: [Character: String] = ["⌃": "control", "⌥": "option", "⇧": "shift", "⌘": "command", "⏎": "return", "⎋": "escape", "⌫": "delete", "↑": "up", "↓": "down", "←": "left", "→": "right"]
        return keys.map { names[$0] ?? String($0) }.joined(separator: " ")
    }
}

/// A row of key caps for the ⌘/ reference and palette rows: several alternatives separated by a thin gap.
struct KeyCaps: View {
    let keys: [String]
    var body: some View { HStack(spacing: Space.x4) { ForEach(keys, id: \.self) { KeyCap($0) } } }
}
