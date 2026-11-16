import SwiftUI

struct KeyCap: View {
    let keys: String
    var dim = false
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

    static var copyCommand: String { Shortcuts.key(.copyCommand)! }

    static func format(control: Bool = false, option: Bool = false, shift: Bool = false, command: Bool = true, key: String) -> String {
        (control ? "⌃" : "") + (option ? "⌥" : "") + (shift ? "⇧" : "") + (command ? "⌘" : "") + key.uppercased()
    }

    static func help(_ label: String, _ keys: String?) -> String { keys.map { "\(display(label))  \(display($0))" } ?? display(label) }

    static func display(_ keys: String) -> String {
        keys.replacingOccurrences(of: "⎋", with: "esc").replacingOccurrences(of: "␣", with: "Space").replacingOccurrences(of: "⇥", with: "Tab")
    }

    static func spoken(_ keys: String) -> String {
        let names: [Character: String] = ["⌃": "control", "⌥": "option", "⇧": "shift", "⌘": "command", "⏎": "return", "⎋": "escape", "⌫": "delete", "↑": "up", "↓": "down", "←": "left", "→": "right"]
        return keys.map { names[$0] ?? String($0) }.joined(separator: " ")
    }
}

struct KeyCaps: View {
    let keys: [String]
    var body: some View { HStack(spacing: Space.x4) { ForEach(keys, id: \.self) { KeyCap($0) } } }
}
