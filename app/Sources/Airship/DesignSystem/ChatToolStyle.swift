import SwiftUI

struct AChatToolStyle: ButtonStyle {
    @State private var hover = false
    @State private var focus = AFocus.shared
    @Environment(\.isEnabled) private var enabled
    @Environment(\.isFocused) private var focused
    @Environment(\.aPreviewState) private var preview
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .background(enabled && (configuration.isPressed || preview == .pressed) ? P.active : enabled && (hover || preview == .hover) ? P.hover : .clear)
            .opacity(enabled ? 1 : 0.5)
            .contentShape(Rectangle())
            .onHover { hover = $0 }
            .focusEffectDisabled()
            .overlay {
                if (focused && focus.viaKeyboard) || preview == .focus {
                    RoundedRectangle(cornerRadius: Radius.r2).inset(by: 3).stroke(P.accent, lineWidth: 2)
                }
            }
            .animation(Motion.hover, value: hover)
    }
}

enum ToolDetail {
    static let lineLimit = 24

    static func needsScroll(_ text: String) -> Bool {
        if text.utf8.count / 60 > lineLimit { return true }
        var lines = 1
        for byte in text.utf8 where byte == 10 {
            lines += 1
            if lines > lineLimit { return true }
        }
        return false
    }
}
