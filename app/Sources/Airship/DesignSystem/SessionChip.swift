import SwiftUI

/// Quiet composer chip. Its full value stays in the tooltip when space is tight.
struct SessionChip: View {
    let value: String
    var editable = true
    let help: String
    var modelDisplay: ModelDisplay? = nil
    var symbol: String? = nil
    var brand: String? = nil
    var dot: Color? = nil
    var key: String? = nil
    var fixed = false
    let action: () -> Void
    @State private var hover = false
    @FocusState private var focused: Bool
    @Environment(\.aPreviewState) private var preview
    @Environment(\.isEnabled) private var enabled
    var body: some View {
        Button(action: action) {
            HStack(spacing: Space.x4) {
                if let dot { Circle().fill(dot).frame(width: 6, height: 6) }
                if let symbol { Image(systemName: symbol).font(.system(size: Space.scaled(11))).foregroundStyle(P.text3) }
                if let brand { ProviderLogo(brand: brand) }
                if let modelDisplay { ProviderLogo(brand: modelDisplay.brand) }
                Text(value).textStyle(.captionMedium).lineLimit(1).truncationMode(.middle).fixedSize(horizontal: fixed, vertical: false)
                if editable { GlyphView(glyph: .chevronDown, size: .sm, color: P.text3).frame(width: 10, height: 10) }
            }.foregroundStyle(P.text2)
        }
        .buttonStyle(SessionChipStyle(editable: editable, hover: hover))
        .disabled(!editable).help(modelDisplay?.help ?? KeyCap.help(help + ": " + value, key))
        .opacity(enabled ? 1 : 0.4)
        .animation(Motion.hover, value: hover)
        .focused($focused).focusEffectDisabled().focusRing(focused || preview == .focus)
        .onHover { hover = $0 }
        .accessibilityLabel(help + ": " + value)
    }
}

private struct SessionChipStyle: ButtonStyle {
    let editable: Bool
    let hover: Bool
    @Environment(\.aIncreasedContrast) private var increased
    @Environment(\.aPreviewState) private var preview
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .padding(.horizontal, Space.x8).frame(height: Space.scaled(24))
            .background(editable ? (configuration.isPressed || preview == .pressed ? P.active : hover || preview == .hover ? P.hover : P.inset) : .clear,
                        in: RoundedRectangle(cornerRadius: Radius.r2))
            .stroked(increased && editable ? P.borderStrong : .clear, radius: Radius.r2)
    }
}
