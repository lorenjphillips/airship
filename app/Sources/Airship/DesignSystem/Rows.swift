import SwiftUI

// Rows, headers, cards and disclosures (§3.11).

/// `ARow(title:, secondary:, age:, chips:, selected:, stale:, ghost:) { mark } trailing: { … }`:
/// the list row, at most two lines. Line 1: mark, title, age, trailing, key-cap slot. Line 2: secondary text
/// with up to two chips right-aligned on the same line. The hover/selection fill is inset `x8` from the column;
/// the mark starts at the gutter, text at `textEdge`, trailing content ends at the gutter. The keyboard accent
/// bar sits inside the fill at its leading edge. `reservesKey` keeps a fixed key-cap slot so meters never shift.
struct ARow<Mark: View, Trailing: View>: View {
    let title: String
    var secondary: String? = nil
    var age: String? = nil
    var chips: [AChipRow.Item] = []
    var selected = false
    var stale = false
    var ghost = false
    var key: String? = nil
    var reservesKey = false
    @ViewBuilder var mark: Mark
    @ViewBuilder var trailing: Trailing
    var action: (() -> Void)? = nil
    @State private var hover = false

    init(title: String, secondary: String? = nil, age: String? = nil, chips: [AChipRow.Item] = [], selected: Bool = false, stale: Bool = false, ghost: Bool = false, key: String? = nil, reservesKey: Bool = false, action: (() -> Void)? = nil, @ViewBuilder mark: () -> Mark, @ViewBuilder trailing: () -> Trailing) {
        self.title = title; self.secondary = secondary; self.age = age; self.chips = chips; self.selected = selected; self.stale = stale; self.ghost = ghost; self.key = key; self.reservesKey = reservesKey; self.action = action; self.mark = mark(); self.trailing = trailing()
    }

    var body: some View {
        // Stale (§3.11): text drops to `text3` (still legible), chips and meters fade with it to 60 %, and the
        // dashed mark carries the state; nothing hovers.
        let textColor = stale ? P.text3 : P.text
        let metaColor = stale ? P.text3 : selected ? P.text2 : P.text3
        let hasSecondary = !(secondary ?? "").isEmpty
        let shape = RoundedRectangle(cornerRadius: Radius.r2, style: .continuous)
        HStack(alignment: .top, spacing: 0) {
            mark.frame(width: 16, height: 16).frame(width: Space.markCol, height: 18, alignment: .leading)
            VStack(alignment: .leading, spacing: Space.x2) {
                HStack(alignment: .firstTextBaseline, spacing: Space.x6) {
                    Text(title).textStyle(.bodyMedium).foregroundStyle(textColor).lineLimit(1).truncationMode(.tail).layoutPriority(1)
                    if let age { Text(age).textStyle(.caption).foregroundStyle(metaColor).lineLimit(1).fixedSize() }
                    Spacer(minLength: Space.x8)
                    trailing.fixedSize().opacity(stale ? 0.6 : 1)
                    if reservesKey || key != nil { Group { if let key { KeyCap(key) } }.frame(width: Space.keySlot, alignment: .trailing) }
                }
                if hasSecondary || !chips.isEmpty {
                    HStack(spacing: Space.x6) {
                        if let secondary, hasSecondary { Text(secondary).textStyle(.small).foregroundStyle(stale ? P.text3 : P.text2).lineLimit(1).truncationMode(.tail) }
                        Spacer(minLength: 0)
                        if !chips.isEmpty { AChipRow(items: chips, limit: 2, compact: true).opacity(stale ? 0.6 : 1).layoutPriority(1) }
                    }
                }
            }
        }
        .padding(.horizontal, Space.gutter - Space.x8)
        .padding(.vertical, Space.x4)
        .frame(minHeight: hasSecondary || !chips.isEmpty ? Space.rowH2 : Space.rowH1, alignment: .center)
        .background {
            ZStack(alignment: .leading) {
                shape.fill(selected ? P.active : hover && !stale ? P.hover : .clear)
                if selected { Rectangle().fill(P.accent).frame(width: 2) }
            }.clipShape(shape)
        }
        .padding(.horizontal, Space.x8)
        .opacity(ghost ? 0.55 : 1)
        .contentShape(Rectangle())
        .onHover { hover = $0 }
        .onTapGesture { action?() }
        .animation(Motion.hover, value: hover)
        .accessibilityElement(children: .combine)
    }
}

extension ARow where Trailing == EmptyView {
    init(title: String, secondary: String? = nil, age: String? = nil, chips: [AChipRow.Item] = [], selected: Bool = false, stale: Bool = false, ghost: Bool = false, key: String? = nil, reservesKey: Bool = false, action: (() -> Void)? = nil, @ViewBuilder mark: () -> Mark) {
        self.init(title: title, secondary: secondary, age: age, chips: chips, selected: selected, stale: stale, ghost: ghost, key: key, reservesKey: reservesKey, action: action, mark: mark, trailing: { EmptyView() })
    }
}

/// `AGroupHeader("Orchestrators")`: `micro` `text3`, 24 h, at the text edge.
struct AGroupHeader: View {
    let text: String
    init(_ text: String) { self.text = text }
    var body: some View {
        Text(text).textStyle(.micro).foregroundStyle(P.text3).lineLimit(1)
            .frame(height: Space.groupH).padding(.leading, Space.textEdge)
            .frame(maxWidth: .infinity, alignment: .leading)
            .accessibilityAddTraits(.isHeader)
    }
}

/// `ASectionTitle("Needs you", count: 3)`: `micro` `text3` at the gutter with an optional `Badge` and trailing content.
struct ASectionTitle<Trailing: View>: View {
    let text: String
    var count: Int = 0
    @ViewBuilder var trailing: Trailing
    init(_ text: String, count: Int = 0, @ViewBuilder trailing: () -> Trailing) { self.text = text; self.count = count; self.trailing = trailing() }
    var body: some View {
        HStack(spacing: Space.x6) {
            Text(text).textStyle(.micro).foregroundStyle(P.text3).lineLimit(1)
            Badge(count)
            Spacer(minLength: Space.x8)
            trailing
        }
        .frame(minHeight: Space.groupH).padding(.horizontal, Space.gutter)
        .accessibilityAddTraits(.isHeader)
    }
}
extension ASectionTitle where Trailing == EmptyView {
    init(_ text: String, count: Int = 0) { self.init(text, count: count, trailing: { EmptyView() }) }
}

/// `ADisclosure("Other panes", count: 3, isExpanded: $open) { … }`: 28 h quiet row with a rotating chevron;
/// content indents to the text edge.
struct ADisclosure<Content: View>: View {
    let title: String
    var count: Int? = nil
    var inset: CGFloat = Space.textEdge
    @Binding var isExpanded: Bool
    @ViewBuilder var content: Content
    @State private var hover = false
    @FocusState private var focused: Bool

    init(_ title: String, count: Int? = nil, inset: CGFloat = Space.textEdge, isExpanded: Binding<Bool>, @ViewBuilder content: () -> Content) {
        self.title = title; self.count = count; self.inset = inset; _isExpanded = isExpanded; self.content = content()
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: Space.x6) {
                GlyphView(glyph: .chevronRight, size: .sm, color: hover ? P.text : P.text2)
                    .rotationEffect(.degrees(isExpanded ? 90 : 0))
                    .frame(width: 10, height: 10)
                Text(count.map { "\(title) · \($0)" } ?? title).textStyle(.small).foregroundStyle(hover ? P.text : P.text2).lineLimit(1)
                Spacer(minLength: 0)
            }
            .padding(.horizontal, Space.x8).frame(height: 28)
            .background(hover ? P.hover : .clear, in: RoundedRectangle(cornerRadius: Radius.r2, style: .continuous))
            .padding(.leading, max(0, inset - Space.x8 - 16))
            .contentShape(Rectangle())
            .onHover { hover = $0 }
            .onTapGesture { toggle() }
            .focusable().focused($focused).focusEffectDisabled()
            .onKeyPress(.leftArrow) { guard isExpanded else { return .ignored }; toggle(); return .handled }
            .onKeyPress(.rightArrow) { guard !isExpanded else { return .ignored }; toggle(); return .handled }
            .onKeyPress(.space) { toggle(); return .handled }
            .accessibilityAddTraits(.isButton)
            .accessibilityValue(isExpanded ? "expanded" : "collapsed")
            if isExpanded { content.padding(.leading, inset).transition(Motion.row) }
        }
        .animation(Motion.fast, value: isExpanded)
    }
    private func toggle() { isExpanded.toggle() }
}

/// `ACard(attention:, selected:) { … }` (§3.11, §6.2): `surface`, 1px `border`, `r3`, 12 pt padding. `attention`
/// draws the 45 % `badFg` outline of a dialog card; `selected` adds `borderStrong` and the accent bar.
struct ACard<Content: View>: View {
    var attention = false
    var selected = false
    var dimmed = false
    @ViewBuilder var content: Content
    init(attention: Bool = false, selected: Bool = false, dimmed: Bool = false, @ViewBuilder content: () -> Content) {
        self.attention = attention; self.selected = selected; self.dimmed = dimmed; self.content = content()
    }
    var body: some View {
        content
            .padding(Space.cardPad)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(P.surface, in: RoundedRectangle(cornerRadius: Radius.r3, style: .continuous))
            .stroked(attention ? P.badFg.opacity(0.45) : selected ? P.borderStrong : P.border, radius: Radius.r3)
            .overlay(alignment: .leading) { if selected { RoundedRectangle(cornerRadius: 1).fill(P.accent).frame(width: 2).padding(.vertical, Space.x8).padding(.leading, -1) } }
            .opacity(dimmed ? 0.7 : 1)
    }
}

/// The quoted recommendation block of a decision card: a 3 pt `accent` bar and `body` text.
struct AQuote: View {
    let text: String
    init(_ text: String) { self.text = text }
    var body: some View {
        HStack(alignment: .top, spacing: Space.x8) {
            RoundedRectangle(cornerRadius: 1.5).fill(P.accent).frame(width: 3)
            Text(text).textStyle(.body).foregroundStyle(P.text).fixedSize(horizontal: false, vertical: true)
        }.fixedSize(horizontal: false, vertical: true)
    }
}

/// A Settings form row: label column 180 pt `small` `text2` right-aligned, control column fills and never
/// pushes the pane wider (previews assert it through `LayoutAssert`). `stacked` puts the label above a control
/// that needs the whole pane (the app-icon picker's six tiles in one row).
struct ASettingsRow<Content: View>: View {
    static var labelWidth: CGFloat { 180 }
    let label: String
    var info: String? = nil
    /// A `monoCaption` block in the Info popover (a framework setting's raw key).
    var code: String? = nil
    var alignment: VerticalAlignment = .firstTextBaseline
    var stacked = false
    @ViewBuilder var content: Content
    @State private var rowWidth: CGFloat = 0
    init(_ label: String, info: String? = nil, code: String? = nil, alignment: VerticalAlignment = .firstTextBaseline, stacked: Bool = false, @ViewBuilder content: () -> Content) { self.label = label; self.info = info; self.code = code; self.alignment = alignment; self.stacked = stacked; self.content = content() }
    var body: some View {
        if stacked {
            VStack(alignment: .leading, spacing: Space.x8) {
                HStack(spacing: Space.x4) {
                    Text(label).textStyle(.small).foregroundStyle(P.text2).lineLimit(1)
                    if let info { Info(info, code: code, size: .sm) }
                }
                content
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .onGeometryChange(for: CGFloat.self) { $0.size.width } action: { w in
                        if rowWidth > 0 { LayoutAssert.check("Settings row “\(label)”", content: w, available: rowWidth) }
                    }
            }
            .onGeometryChange(for: CGFloat.self) { $0.size.width } action: { rowWidth = $0 }
        } else {
            HStack(alignment: alignment, spacing: Space.x12) {
                HStack(spacing: Space.x4) {
                    Spacer(minLength: 0)
                    Text(label).textStyle(.small).foregroundStyle(P.text2).lineLimit(1).multilineTextAlignment(.trailing)
                    if let info { Info(info, code: code, size: .sm) }
                }.frame(width: Self.labelWidth, alignment: .trailing)
                content
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .onGeometryChange(for: CGFloat.self) { $0.size.width } action: { w in
                        if rowWidth > 0 { LayoutAssert.check("Settings row “\(label)”", content: w, available: rowWidth - Self.labelWidth - Space.x12) }
                    }
            }
            .onGeometryChange(for: CGFloat.self) { $0.size.width } action: { rowWidth = $0 }
        }
    }
}
