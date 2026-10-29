import SwiftUI

// Disclosures and Settings rows (§3.11).

/// `ADisclosure("Shells", count: 3, isExpanded: $open) { … }`: 28 h quiet row with a rotating chevron;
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
            .padding(.horizontal, Space.x8).frame(height: Space.scaled(28))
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

/// A Settings form row: label column 180 pt `small` `text2` right-aligned, control column fills and never
/// pushes the pane wider (previews assert it through `LayoutAssert`). `stacked` puts the label above a control
/// that needs the whole pane (the app-icon picker's six tiles in one row).
struct ASettingsRow<Content: View>: View {
    static var labelWidth: CGFloat { 160 }
    let label: String
    var info: String? = nil
    /// A `monoCaption` block in the Info popover (a framework setting's raw key).
    var code: String? = nil
    var alignment: VerticalAlignment = .firstTextBaseline
    var stacked = false
    @ViewBuilder var content: Content
    @State private var rowWidth: CGFloat = 0
    @State private var contentWidth: CGFloat = 0
    init(_ label: String, info: String? = nil, code: String? = nil, alignment: VerticalAlignment = .firstTextBaseline, stacked: Bool = false, @ViewBuilder content: () -> Content) { self.label = label; self.info = info; self.code = code; self.alignment = alignment; self.stacked = stacked; self.content = content() }
    var body: some View {
        row.task(id: [rowWidth, contentWidth]) {
            guard LayoutAssert.enabled else { return }
            // Both geometry callbacks must settle after zoom changes the pane's padding.
            // Comparing a new content width with the prior proposal reports false overflow.
            do { try await Task.sleep(for: .milliseconds(100)) } catch { return }
            guard !Task.isCancelled, rowWidth > 0 else { return }
            LayoutAssert.check("Settings row “\(label)”", content: contentWidth,
                               available: stacked ? rowWidth : rowWidth - Self.labelWidth - Space.x12)
        }
    }

    @ViewBuilder private var row: some View {
        if stacked {
            VStack(alignment: .leading, spacing: Space.x8) {
                HStack(spacing: Space.x4) {
                    Text(label).textStyle(.small).foregroundStyle(P.text2).fixedSize(horizontal: false, vertical: true).help(info ?? label)
                    if let info, InfoPurpose.isRisk(info) { Info(info, code: code, size: .sm) }
                }
                content
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .onGeometryChange(for: CGFloat.self) { $0.size.width } action: { w in
                        contentWidth = w
                    }
            }
            .onGeometryChange(for: CGFloat.self) { $0.size.width } action: { rowWidth = $0 }
        } else {
            HStack(alignment: alignment, spacing: Space.x12) {
                HStack(spacing: Space.x4) {
                    Text(label).textStyle(.small).foregroundStyle(P.text2).fixedSize(horizontal: false, vertical: true).help(info ?? label).multilineTextAlignment(.leading)
                    if let info, InfoPurpose.isRisk(info) { Info(info, code: code, size: .sm) }
                }.frame(width: Self.labelWidth, alignment: .leading)
                content
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .onGeometryChange(for: CGFloat.self) { $0.size.width } action: { w in
                        contentWidth = w
                    }
            }
            .onGeometryChange(for: CGFloat.self) { $0.size.width } action: { rowWidth = $0 }
        }
    }
}
