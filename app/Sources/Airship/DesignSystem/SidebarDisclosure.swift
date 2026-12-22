import SwiftUI

struct SidebarDisclosure: View {
    let open: Bool
    let label: String
    var locked = false
    let action: () -> Void
    @FocusState private var focused: Bool
    var body: some View {
        Button(action: action) {
            Image(systemName: "chevron.right").font(.appSystem(size: 9, weight: .medium))
                .rotationEffect(.degrees(open ? 90 : 0))
                .foregroundStyle(P.text3).frame(width: 20, height: Space.scaled(24))
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain).focused($focused).focusEffectDisabled().focusRing(focused)
        .disabled(locked)
        .onKeyPress(.leftArrow) { if open { action() }; return .handled }
        .onKeyPress(.rightArrow) { if !open { action() }; return .handled }
        .accessibilityLabel((open ? "Collapse " : "Expand ") + label)
        .help(locked ? "Clear the filter to collapse " + label : (open ? "Collapse " : "Expand ") + label)
    }
}

