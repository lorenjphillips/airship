import SwiftUI

// Buttons (§3.1–3.3). Every button in the app is one of these; no stock macOS button style is used.

enum AButtonKind { case primary, secondary, quiet, destructive, destructiveFilled, link
    static let ghost = AButtonKind.quiet }

enum AButtonSize {
    case sm, md, lg
    var height: CGFloat { switch self { case .sm: return 24; case .md: return 28; case .lg: return 32 } }
    var pad: CGFloat { switch self { case .sm: return 8; case .md: return 12; case .lg: return 16 } }
    var minWidth: CGFloat { self == .sm ? 0 : 64 }
    var type: AType { self == .sm ? .captionMedium : .bodyMedium }
}

/// `AButton("Reconnect", kind: .secondary, size: .md, key: "⌘R") { … }`
/// The tooltip is mandatory and carries the key; the cap shows at every size (14 pt at `sm`) unless the column
/// is compact; `loading` swaps the label for an arc and keeps the width.
/// `glyph` draws a hairline glyph before the label (the footer's `+ New`), never a typed symbol.
struct AButton: View {
    let label: String
    var kind: AButtonKind = .secondary
    var size: AButtonSize = .md
    var key: String? = nil
    var loading = false
    var help: String? = nil
    var glyph: Glyph? = nil
    let action: () -> Void
    @State private var hover = false
    @FocusState private var focused: Bool
    @Environment(\.aCompact) private var compact
    @Environment(\.isEnabled) private var enabled

    init(_ label: String, kind: AButtonKind = .secondary, size: AButtonSize = .md, key: String? = nil, loading: Bool = false, help: String? = nil, glyph: Glyph? = nil, action: @escaping () -> Void) {
        self.label = label; self.kind = kind; self.size = size; self.key = key; self.loading = loading; self.help = help; self.glyph = glyph; self.action = action
    }

    private var glyphColor: Color {
        if dimmed { return P.text3 }
        switch kind {
        case .primary: return P.onAccent
        case .secondary: return P.text2
        case .quiet: return hover ? P.text : P.text2
        case .destructive: return P.badFg
        case .destructiveFilled: return P.onBad
        case .link: return P.accentText
        }
    }

    private var dimmed: Bool { !enabled && !loading }

    var body: some View {
        Button { if !loading { action() } } label: {
            HStack(spacing: Space.x4) {
                if let glyph { GlyphView(glyph: glyph, size: .sm, color: glyphColor).padding(.leading, -Space.x2) }
                Text(label).lineLimit(1).fixedSize(horizontal: true, vertical: false)
                // Every size shows its cap (a 14 pt one at `sm`); only a narrow column (< 360 pt) drops them.
                if let key, !compact, kind != .link {
                    KeyCap(key, dim: true, onFill: dimmed ? nil : kind == .primary ? P.onAccent : kind == .destructiveFilled ? P.onBad : nil, compact: size == .sm).padding(.leading, Space.x2)
                }
            }
        }
        .buttonStyle(AButtonStyle(kind: kind, size: size, hover: hover, loading: loading))
        .focused($focused).focusEffectDisabled()
        .focusRing(focused, radius: Radius.r2)
        .onHover { hover = $0 }
        .help(KeyCap.help(help ?? label, key))
        .accessibilityLabel(label)
    }
}

struct AButtonStyle: ButtonStyle {
    let kind: AButtonKind
    @Environment(\.aIncreasedContrast) private var increasedContrast
    var size: AButtonSize = .md
    var hover = false
    var loading = false
    @State private var localHover = false
    @Environment(\.isFocused) private var focused
    @Environment(\.aPreviewState) private var preview
    @Environment(\.isEnabled) private var enabled

    func makeBody(configuration: Configuration) -> some View {
        let dimmed = !enabled && !loading
        let pressed = (configuration.isPressed || preview == .pressed) && !dimmed
        let hovering = (hover || localHover || preview == .hover) && !dimmed
        let fg = foreground(pressed: pressed, hovering: hovering)
        ZStack {
            configuration.label.opacity(loading ? 0 : 1)
            if loading { ASpinner(size: 12, color: fg) }
        }
        .textStyle(size.type)
        .foregroundStyle(fg)
        .padding(.horizontal, kind == .link ? 0 : size.pad)
        .frame(height: kind == .link ? nil : size.height)
        .frame(minWidth: kind == .link ? 0 : size.minWidth)
        .background(background(pressed: pressed, hovering: hovering), in: RoundedRectangle(cornerRadius: Radius.r2, style: .continuous))
        .stroked(border(pressed: pressed), radius: Radius.r2)
        .underline(kind == .link && hovering)
        .contentShape(RoundedRectangle(cornerRadius: Radius.r2, style: .continuous))
        .focusEffectDisabled()
        .focusRing(focused || preview == .focus, radius: Radius.r2)
        .onHover { localHover = $0 }
        .animation(Motion.hover, value: hovering)
    }

    /// Disabled (not loading): a neutral fill and a `text3` label for every kind, no accent or destructive wash.
    private var dimmed: Bool { !enabled && !loading }

    private func foreground(pressed: Bool, hovering: Bool) -> Color {
        if dimmed { return P.text3 }
        switch kind {
        case .primary: return P.onAccent
        case .secondary: return P.text
        case .quiet: return hovering || pressed ? P.text : P.text2
        case .destructive: return P.badFg
        case .destructiveFilled: return P.onBad
        case .link: return P.accentText
        }
    }
    private func background(pressed: Bool, hovering: Bool) -> Color {
        if dimmed { return kind == .quiet || kind == .link ? .clear : P.hover }
        switch kind {
        case .primary: return pressed ? P.accentActive : hovering ? P.accentHover : P.accent
        case .secondary: return pressed ? P.active : hovering ? P.hover : P.inset
        case .quiet: return pressed ? P.active : hovering ? P.hover : .clear
        case .destructive: return pressed || hovering ? P.badSoft : .clear
        case .destructiveFilled: return P.badFg.opacity(pressed ? 0.9 : hovering ? 0.94 : 1)
        case .link: return .clear
        }
    }
    private func border(pressed: Bool) -> Color {
        if increasedContrast && kind != .link { return P.borderStrong }
        if dimmed { return kind == .secondary ? P.border : .clear }
        switch kind {
        case .secondary: return P.border
        case .destructive: return P.badFg.opacity(pressed ? 1 : 0.4)
        default: return .clear
        }
    }
}

/// Shared icon control for the custom glyph set and the toolbar's SF Symbols.
struct AIconButton: View {
    var glyph: Glyph = .info
    var symbol: String? = nil
    var size: AButtonSize = .sm
    var tint: Color? = nil
    var active = false
    let help: String
    let action: () -> Void
    @FocusState private var focused: Bool

    init(_ glyph: Glyph, size: AButtonSize = .sm, tint: Color? = nil, active: Bool = false, help: String, action: @escaping () -> Void) {
        self.glyph = glyph; self.size = size; self.tint = tint; self.active = active; self.help = help; self.action = action
    }
    init(_ symbol: String, size: AButtonSize = .md, tint: Color? = nil, active: Bool = false, help: String, action: @escaping () -> Void) {
        self.symbol = symbol; self.size = size; self.tint = tint; self.active = active; self.help = help; self.action = action
    }
    var body: some View {
        Button(action: action) {
            if let symbol { Image(systemName: symbol).font(.system(size: 14, weight: .regular)) }
            else { GlyphView(glyph: glyph, size: .md, color: tint ?? P.text2, lineWidth: 1.25).scaleEffect(0.875) }
        }
        .buttonStyle(AIconStyle(size: size, tint: tint, active: active))
        .focused($focused).focusEffectDisabled().focusRing(focused)
        .help(help).accessibilityLabel(help)
    }
}

struct AIconStyle: ButtonStyle {
    var size: AButtonSize = .md
    var tint: Color? = nil
    var active = false
    @Environment(\.aIncreasedContrast) private var increasedContrast
    @State private var hover = false
    @Environment(\.isEnabled) private var enabled
    @Environment(\.isFocused) private var focused
    @Environment(\.aPreviewState) private var preview
    func makeBody(configuration: Configuration) -> some View {
        let pressed = configuration.isPressed || preview == .pressed
        let hovering = hover || preview == .hover
        configuration.label
            .foregroundStyle(tint ?? (hovering || active ? P.text : P.text2))
            .frame(width: size == .sm ? 24 : 28, height: size == .sm ? 24 : 28)
            .background(enabled && (pressed || active) ? P.active : enabled && hovering ? P.hover : .clear,
                        in: RoundedRectangle(cornerRadius: Radius.r2, style: .continuous))
            .stroked(increasedContrast ? P.borderStrong : .clear)
            .opacity(enabled ? 1 : 0.4)
            .contentShape(RoundedRectangle(cornerRadius: Radius.r2, style: .continuous))
            .onHover { hover = $0 }
            .focusEffectDisabled().focusRing(focused || preview == .focus)
            .animation(Motion.hover, value: hover)
    }
}

extension ButtonStyle where Self == AButtonStyle {
    static func airship(_ kind: AButtonKind = .secondary, size: AButtonSize = .md) -> AButtonStyle {
        AButtonStyle(kind: kind, size: size)
    }
}

/// Two-step destructive action (§3.1): press once to arm (`destructiveFilled` with the full verb and object),
/// press again, ⏎ or the same shortcut to confirm; ⎋ or `Motion.arm` seconds disarm. Replaces every alert.
struct AConfirm: View {
    let label: String
    var armedLabel: String? = nil
    var size: AButtonSize = .md
    var key: String? = nil
    var help: String? = nil
    let action: () -> Void
    @State private var armed = false
    @State private var timer: Task<Void, Never>?

    init(_ label: String, armedLabel: String? = nil, size: AButtonSize = .md, key: String? = nil, help: String? = nil, action: @escaping () -> Void) {
        self.label = label; self.armedLabel = armedLabel; self.size = size; self.key = key; self.help = help; self.action = action
    }

    var body: some View {
        AButton(armed ? (armedLabel ?? label) : label, kind: armed ? .destructiveFilled : .destructive, size: size, key: key,
                help: armed ? "Press again to confirm · ⎋ cancels" : help) { armed ? fire() : arm() }
            .onKeyPress(.escape) { guard armed else { return .ignored }; disarm(); return .handled }
            .onKeyPress(.return) { guard armed else { return .ignored }; fire(); return .handled }
            .onDisappear { timer?.cancel() }
            .animation(Motion.fast, value: armed)
    }
    private func arm() {
        armed = true
        timer?.cancel()
        timer = Task { try? await Task.sleep(for: .seconds(Motion.arm)); if !Task.isCancelled { disarm() } }
    }
    private func disarm() { armed = false; timer?.cancel() }
    private func fire() { disarm(); action() }
}

/// `APill(help: "Permissions · Asks first  ⌥⌘P") { PermissionMark(…) }` (§3.9): a clickable pill around a mark
/// or a short label, 20 h, `r2`; hover `hover`, pressed `active`, focus ring, mandatory tooltip with the key.
/// Used by the host header's permission pill, Settings' permission cells and the footer's unattended count.
struct APill<Content: View>: View {
    var help: String
    var key: String? = nil
    let action: () -> Void
    @ViewBuilder var content: Content
    @State private var hover = false
    @FocusState private var focused: Bool

    init(help: String, key: String? = nil, action: @escaping () -> Void, @ViewBuilder content: () -> Content) {
        self.help = help; self.key = key; self.action = action; self.content = content()
    }

    var body: some View {
        Button(action: action) {
            content
                .padding(.horizontal, Space.x4).frame(minHeight: 20)
                .contentShape(RoundedRectangle(cornerRadius: Radius.r2, style: .continuous))
        }
        .buttonStyle(APillStyle(hover: hover))
        .padding(.horizontal, -Space.x4)
        .focused($focused).focusEffectDisabled().focusRing(focused)
        .onHover { hover = $0 }
        .help(KeyCap.help(help, key))
        .accessibilityLabel(help)
    }
}

struct APillStyle: ButtonStyle {
    let hover: Bool
    @Environment(\.isEnabled) private var enabled
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .background(configuration.isPressed && enabled ? P.active : hover && enabled ? P.hover : .clear, in: RoundedRectangle(cornerRadius: Radius.r2, style: .continuous))
            .opacity(enabled ? 1 : 0.5)
            .animation(Motion.hover, value: hover)
    }
}

/// One segment of `ASegmented`.
struct ASegment<T: Hashable>: Identifiable {
    let value: T
    let label: String
    var id: T { value }
    init(_ value: T, _ label: String) { self.value = value; self.label = label }
}

/// Segmented control (§3.3): `inset` track, sliding `pill` with a hairline in both appearances, ←/→ and 1–n
/// when focused. Max four segments.
struct ASegmented<T: Hashable>: View {
    let segments: [ASegment<T>]
    @Binding var selection: T
    var size: AButtonSize = .md
    @Environment(\.aPreviewState) private var preview
    @Environment(\.isEnabled) private var enabled
    @State private var hovered: T?
    @Namespace private var pill
    @FocusState private var focused: Bool

    init(_ segments: [ASegment<T>], selection: Binding<T>, size: AButtonSize = .md) {
        self.segments = Array(segments.prefix(ASegmentedLimit.max)); _selection = selection; self.size = size
    }

    var body: some View {
        HStack(spacing: 0) {
            ForEach(segments) { seg in
                let selected = seg.value == selection
                Button { select(seg.value) } label: { Text(seg.label).lineLimit(1)
                    .textStyle(size == .sm ? .captionMedium : .bodyMedium)
                    .foregroundStyle(selected ? P.text : P.text2)
                    .padding(.horizontal, 10)
                    .frame(maxWidth: .infinity)
                    .frame(height: (size == .sm ? 24 : 28) - 4)
                    .background {
                        if selected {
                            RoundedRectangle(cornerRadius: Radius.r2 - 1, style: .continuous)
                                .fill(P.pill)
                                .stroked(P.pillBorder, radius: Radius.r2 - 1)
                                .matchedGeometryEffect(id: "pill", in: pill, properties: Motion.reduced ? [] : .frame)
                        }
                    }
                    .background(!selected && hovered == seg.value ? P.hover : .clear, in: Capsule())
                    }
                    .buttonStyle(.plain)
                    .onHover { hovered = $0 ? seg.value : nil }
                    .accessibilityAddTraits(selected ? [.isSelected, .isButton] : .isButton)
            }
        }
        .padding(Space.x2)
        .background(P.inset, in: RoundedRectangle(cornerRadius: Radius.r3, style: .continuous))
        .opacity(enabled ? 1 : 0.4)
        .fixedSize(horizontal: false, vertical: true)
        .focusable().focused($focused).focusEffectDisabled().focusRing(focused || preview == .focus)
        .onKeyPress(.leftArrow) { step(-1) }
        .onKeyPress(.rightArrow) { step(1) }
        .onKeyPress(characters: .decimalDigits) { press in
            guard let n = Int(press.characters), (1...segments.count).contains(n) else { return .ignored }
            select(segments[n - 1].value); return .handled
        }
        .accessibilityElement(children: .contain)
    }
    private func select(_ v: T) { guard enabled else { return }; withAnimation(Motion.hover) { selection = v } }
    private func step(_ delta: Int) -> KeyPress.Result {
        guard let i = segments.firstIndex(where: { $0.value == selection }) else { return .ignored }
        let j = i + delta
        guard segments.indices.contains(j) else { return .handled }
        select(segments[j].value); return .handled
    }
}

extension ASegmented where T == String {
    /// `ASegmented(["System", "Light", "Dark"], selection: $theme)` with the labels as values.
    init(_ labels: [String], selection: Binding<String>, size: AButtonSize = .md) {
        self.init(labels.map { ASegment($0, $0) }, selection: selection, size: size)
    }
}

// MARK: Environment

/// Set by narrow columns (< 360 pt) so buttons drop their key caps.
private struct ACompactKey: EnvironmentKey { static let defaultValue = false }
extension EnvironmentValues {
    var aCompact: Bool { get { self[ACompactKey.self] } set { self[ACompactKey.self] = newValue } }
}
