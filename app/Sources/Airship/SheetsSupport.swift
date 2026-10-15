import SwiftUI
import AppKit

// Small helpers shared by the sheets and Settings (owned with them). They compose design-system tokens and
// components only; nothing here is a stock control.

/// Code in a chip (§6.8): `monoCaption` on `inset`, `r1`, middle-truncated. Ignored-file examples, recovery commands.
struct MonoChip: View {
    let text: String
    var maxWidth: CGFloat = 220
    init(_ text: String, maxWidth: CGFloat = 220) { self.text = text; self.maxWidth = maxWidth }
    var body: some View {
        Text(text).textStyle(.monoCaption).foregroundStyle(P.text).lineLimit(1).truncationMode(.middle)
            .padding(.horizontal, Space.x6).frame(height: 18)
            .background(P.inset, in: RoundedRectangle(cornerRadius: Radius.r1, style: .continuous))
            .frame(maxWidth: maxWidth, alignment: .leading)
            .fixedSize()
            .help(text)
            .textSelection(.enabled)
    }
}

/// A command that must stay whole (a move's recovery command): `monoCaption` on `inset`, `r1`, wrapping up to
/// `lines` lines across the sheet instead of truncating. The chip above is for ids and examples.
struct MonoBlock: View {
    let text: String
    var lines = 3
    init(_ text: String, lines: Int = 3) { self.text = text; self.lines = lines }
    var body: some View {
        Text(text).textStyle(.monoCaption).foregroundStyle(P.text).lineLimit(lines).truncationMode(.middle)
            .fixedSize(horizontal: false, vertical: true)
            .padding(.horizontal, Space.x8).padding(.vertical, Space.x6)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(P.inset, in: RoundedRectangle(cornerRadius: Radius.r1, style: .continuous))
            .textSelection(.enabled)
            .help(text)
    }
}

/// One soft line inside a sheet body (the Move sheet's permission note): tone fill, `r3`, one `small` line,
/// optional `Info`. Unlike `ABanner` it carries no gutter of its own.
struct ANote: View {
    var tone: Tone = .warn
    let text: String
    var info: String? = nil
    var body: some View {
        let t = P.tone(tone)
        HStack(spacing: Space.x4) {
            Text(text).textStyle(.small).foregroundStyle(tone == .info ? P.accentText : t.fg).lineLimit(2)
            if let info { Info(info, size: .sm) }
            Spacer(minLength: 0)
        }
        .padding(.vertical, 10).padding(.horizontal, Space.x12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(t.soft, in: RoundedRectangle(cornerRadius: Radius.r3, style: .continuous))
        .accessibilityLabel(text)
    }
}

/// A block label inside a sheet (Carries · Leaves · Plan · Checks · Events · Recovery): the same `captionMedium`
/// `text2` style as the field labels around it (`ALabel`), so one sheet never mixes two label styles.
struct ABlockLabel: View {
    let text: String
    var info: String? = nil
    init(_ text: String, info: String? = nil) { self.text = text; self.info = info }
    var body: some View { ALabel(text, info: info) }
}

/// A quiet `sm` button that opens an `AMenu` ("Another host ⌄" on a move row). `isPresented` lets a row's
/// chord open the same menu.
struct AMenuButton: View {
    let label: String
    let items: [AMenuItem]
    var size: AButtonSize = .sm
    var help: String? = nil
    private var external: Binding<Bool>?
    @State private var local = false
    init(_ label: String, items: [AMenuItem], size: AButtonSize = .sm, help: String? = nil, isPresented: Binding<Bool>? = nil) {
        self.label = label; self.items = items; self.size = size; self.help = help; self.external = isPresented
    }
    var body: some View {
        let open = external ?? $local
        AButton(label, kind: .quiet, size: size, help: help) { open.wrappedValue.toggle() }
            .popover(isPresented: open, arrowEdge: .bottom) { AMenu(items: items) { open.wrappedValue = false } }
    }
}

/// Chips that wrap onto further rows (plan chips, ignored examples). Rows never exceed the proposed width.
struct AFlow: Layout {
    var spacing: CGFloat = Space.x4
    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        let width = proposal.width ?? .infinity
        var x: CGFloat = 0, y: CGFloat = 0, rowH: CGFloat = 0, widest: CGFloat = 0
        for s in subviews {
            let sz = s.sizeThatFits(.unspecified)
            if x > 0, x + sz.width > width { x = 0; y += rowH + spacing; rowH = 0 }
            x += sz.width + spacing; rowH = max(rowH, sz.height); widest = max(widest, x - spacing)
        }
        return CGSize(width: width == .infinity ? widest : width, height: y + rowH)
    }
    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        var x: CGFloat = 0, y: CGFloat = 0, rowH: CGFloat = 0
        for s in subviews {
            let sz = s.sizeThatFits(.unspecified)
            if x > 0, x + sz.width > bounds.width { x = 0; y += rowH + spacing; rowH = 0 }
            s.place(at: CGPoint(x: bounds.minX + x, y: bounds.minY + y), proposal: ProposedViewSize(sz))
            x += sz.width + spacing; rowH = max(rowH, sz.height)
        }
    }
}

/// A field label above its control, the sheet form idiom (§3.4) for controls that carry no label of their own.
struct ALabelled<Content: View>: View {
    let label: String
    var info: String? = nil
    @ViewBuilder var content: Content
    init(_ label: String, info: String? = nil, @ViewBuilder content: () -> Content) { self.label = label; self.info = info; self.content = content() }
    var body: some View {
        VStack(alignment: .leading, spacing: Space.x4) { ALabel(label, info: info); content }
    }
}

/// A short "Saved" confirmation shown for two seconds after a commit-on-change control saves (§6.10 Models).
struct ASavedMark: View {
    let shown: Bool
    var body: some View {
        if shown { Text("Saved").textStyle(.caption).foregroundStyle(P.okFg).transition(.opacity) }
    }
}
