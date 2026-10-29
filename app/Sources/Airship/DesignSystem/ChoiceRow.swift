import SwiftUI

/// A readable answer with a stable key column and the complete payload in help.
struct AChoiceRow: View {
    let label: String
    var number: Int? = nil
    var key: String? = nil
    var primary = false
    var destructive = false
    var focus: FocusState<Int?>.Binding? = nil
    var focusValue = 0
    let action: () -> Void
    @FocusState private var focused: Bool
    @Environment(\.aPreviewState) private var preview

    @ViewBuilder var body: some View {
        if let focus { control.focusable().focused(focus, equals: focusValue) }
        else { control.focusable().focused($focused) }
    }

    private var control: some View {
        Button(action: action) {
            HStack(alignment: .firstTextBaseline, spacing: 6) {
                if let cap = number.map(String.init) ?? key { KeyCap(cap, compact: true).frame(minWidth: Space.scaled(16)) }
                Text(label).font(.appSystem(size: 13, weight: primary ? .medium : .regular))
                    .lineLimit(nil).multilineTextAlignment(.leading)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .fixedSize(horizontal: false, vertical: true)
            }.padding(.horizontal, Space.scaled(8)).padding(.vertical, Space.scaled(4)).frame(minHeight: Space.scaled(28))
        }
        .buttonStyle(AChoiceStyle(primary: primary, destructive: destructive))
        .focusEffectDisabled().focusRing(focused || focus?.wrappedValue == focusValue || preview == .focus, radius: Radius.r2)
        .help(label).accessibilityLabel(label)
    }

    static func isDestructive(_ label: String) -> Bool {
        let word = label.lowercased().split { !$0.isLetter }.first.map(String.init) ?? ""
        return ["no", "deny", "reject", "cancel"].contains(word)
    }
}

struct AChoiceStyle: ButtonStyle {
    var primary = false
    var destructive = false
    @State private var hover = false
    @Environment(\.aIncreasedContrast) private var increased
    @Environment(\.aPreviewState) private var preview
    @Environment(\.isEnabled) private var enabled
    func makeBody(configuration: Configuration) -> some View {
        let pressed = enabled && (configuration.isPressed || preview == .pressed)
        let hovering = enabled && (hover || preview == .hover)
        configuration.label
            .foregroundStyle(!enabled ? P.text3 : destructive ? P.badFg : P.text)
            .background(pressed ? P.active : hovering ? (destructive ? P.badSoft : P.hover) : primary && enabled ? P.accentSoft : P.inset,
                        in: RoundedRectangle(cornerRadius: Radius.r2, style: .continuous))
            .stroked(primary && enabled ? P.accent : increased ? P.borderStrong : P.border, radius: Radius.r2)
            .contentShape(RoundedRectangle(cornerRadius: Radius.r2, style: .continuous))
            .onHover { hover = $0 }.animation(Motion.hover, value: hover)
    }
}
