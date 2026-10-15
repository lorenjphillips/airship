import SwiftUI
import AppKit

/// Settings → Appearance → App icon (system.md §4.4): 48 pt tiles with names in `caption`, wrapping on an
/// `inset` well so the row never widens the pane. Click, or ←/→ then Space or ⏎, applies the icon immediately
/// through `AppIconManager` and stores `appIcon`. The current tile carries a `borderStrong` outline; the
/// keyboard cursor carries the focus ring. The explanation lives on the Settings row's `Info`, not here.
struct AppIconPicker: View {
    @AppStorage(AppIconManager.key) private var appIcon = AppIconManager.defaultID
    @State private var cursor = 0
    @FocusState private var focused: Bool
    private let icons = AppIconManager.all
    private let tile: CGFloat = 48

    var body: some View {
        AFlow(spacing: Space.x8) {
            ForEach(Array(icons.enumerated()), id: \.element.id) { index, icon in
                AppIconTile(icon: icon, size: tile, selected: appIcon == icon.id, cursor: focused && cursor == index) {
                    cursor = index; choose(icon.id)
                }
            }
        }
        .padding(Space.x8)
        .background(P.inset, in: RoundedRectangle(cornerRadius: Radius.r3, style: .continuous))
        .focusable()
        .focused($focused)
        .focusEffectDisabled()
        .onKeyPress(.leftArrow) { move(-1) }
        .onKeyPress(.rightArrow) { move(1) }
        .onKeyPress(.space) { choose(icons[cursor].id); return .handled }
        .onKeyPress(.return) { choose(icons[cursor].id); return .handled }
        .onAppear { cursor = icons.firstIndex { $0.id == appIcon } ?? 0 }
        .accessibilityElement(children: .contain)
        .accessibilityLabel("App icon")
    }

    private func move(_ delta: Int) -> KeyPress.Result {
        cursor = min(icons.count - 1, max(0, cursor + delta))
        return .handled
    }

    private func choose(_ id: String) {
        withAnimation(Motion.hover) { appIcon = id }
        AppIconManager.select(id)
    }
}

/// One tile: the icon preview on a `hover`-able cell with a hairline `border` ring (so Paper reads as a tile on
/// a light canvas), the name beneath. Previews come from the bundled `.icns`; without assets the cell shows the
/// mark on a `surface` square so the picker still lays out.
private struct AppIconTile: View {
    let icon: AppIcon
    let size: CGFloat
    let selected: Bool
    let cursor: Bool
    let action: () -> Void
    @State private var hover = false

    var body: some View {
        Button(action: action) {
            VStack(spacing: Space.x6) {
                preview
                    .frame(width: size, height: size)
                    .padding(Space.x4)
                    .background(hover ? P.hover : .clear, in: RoundedRectangle(cornerRadius: Radius.r3, style: .continuous))
                    .stroked(selected ? P.borderStrong : P.border, radius: Radius.r3)
                    .focusRing(cursor, radius: Radius.r3)
                Text(icon.name).textStyle(selected ? .captionMedium : .caption).foregroundStyle(selected ? P.text : P.text2).lineLimit(1)
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .onHover { hover = $0 }
        .help(selected ? "\(icon.name) · current" : icon.name)
        .accessibilityLabel("App icon \(icon.name)")
        .accessibilityAddTraits(selected ? [.isButton, .isSelected] : .isButton)
    }

    @ViewBuilder private var preview: some View {
        if let image = AppIconManager.image(for: icon.id) {
            Image(nsImage: image).resizable().interpolation(.high).aspectRatio(contentMode: .fit)
        } else {
            RoundedRectangle(cornerRadius: 10, style: .continuous).fill(P.surface)
                .overlay(BrandMarkShape().fill(P.text3).padding(Space.x12))
                .padding(Space.x4)
        }
    }
}
