import SwiftUI
import AppKit

/// The ring's size (§3.10): `md` (14 pt, 1.25 pt stroke) after `body` and `heading` text; `sm` (12 pt, 1 pt)
/// after `small`, `caption`, `captionMedium`, `micro` and mono text, where a 14 pt ring would outweigh the line.
enum InfoSize {
    case sm, md
    var ring: CGFloat { self == .sm ? 12 : 14 }
    var stroke: CGFloat { self == .sm ? 1 : 1.25 }
    /// The size that suits text in `style`.
    static func after(_ style: AType) -> InfoSize {
        switch style {
        case .display, .title, .heading, .body, .bodyMedium: return .md
        default: return .sm
        }
    }
}

/// `Info("…", code: "airship …", link: URL, size: .sm)` (§3.10): the `info` glyph placed after the label it
/// explains. Hover shows the tooltip; click or ⏎ opens a `raised` popover with the text, an optional
/// `monoCaption` block and an optional "Learn more" link. Any sentence over ~60 characters lives here.
struct Info: View {
    let text: String
    var code: String? = nil
    var link: URL? = nil
    var linkLabel = "Learn more"
    var size: InfoSize = .md
    @State private var open = false
    @State private var hover = false
    @FocusState private var focused: Bool

    init(_ text: String, code: String? = nil, link: URL? = nil, linkLabel: String = "Learn more", size: InfoSize = .md) {
        self.text = text; self.code = code; self.link = link; self.linkLabel = linkLabel; self.size = size
    }

    var body: some View {
        Button { open.toggle() } label: {
            GlyphView(glyph: .info, size: size == .sm ? .sm : .md, color: hover || open ? P.text2 : P.text3, lineWidth: size.stroke)
                .frame(width: 18, height: 18)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .focused($focused).focusEffectDisabled().focusRing(focused, radius: Radius.r1)
        .onHover { hover = $0 }
        .help(code.map { "\(text)\n\($0)" } ?? text)
        .accessibilityLabel("info, \(text)")
        .popover(isPresented: $open, arrowEdge: .bottom) {
            APopoverBody {
                VStack(alignment: .leading, spacing: Space.x8) {
                    Text(text).textStyle(.small).foregroundStyle(P.text).fixedSize(horizontal: false, vertical: true)
                    if let code {
                        Text(code).textStyle(.monoCaption).foregroundStyle(P.text).textSelection(.enabled)
                            .padding(.horizontal, Space.x8).padding(.vertical, Space.x6)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .background(P.inset, in: RoundedRectangle(cornerRadius: Radius.r1, style: .continuous))
                    }
                    if let link { AButton(linkLabel, kind: .link, size: .sm) { NSWorkspace.shared.open(link) } }
                }
            }
        }
    }
}

/// The body of every popover (§3.10): `raised`, 10 × 12 padding, max width 280.
struct APopoverBody<Content: View>: View {
    var maxWidth: CGFloat = 280
    @ViewBuilder let content: Content
    var body: some View {
        content
            .padding(.vertical, 10).padding(.horizontal, Space.x12)
            .frame(maxWidth: maxWidth, alignment: .leading)
            .fixedSize(horizontal: false, vertical: true)
            .modifier(ASurface(floating: true))
            .presentationBackground(P.raised)
    }
}

/// A label with an optional trailing `Info` sized to the label's type; the field-label row used above inputs and in Settings.
struct ALabel: View {
    let text: String
    var info: String? = nil
    var code: String? = nil
    var style: AType = .captionMedium
    var color: Color = P.text2
    init(_ text: String, info: String? = nil, code: String? = nil, style: AType = .captionMedium, color: Color = P.text2) {
        self.text = text; self.info = info; self.code = code; self.style = style; self.color = color
    }
    var body: some View {
        HStack(spacing: Space.x4) {
            Text(text).textStyle(style).foregroundStyle(color).lineLimit(1).help(info ?? text)
            if let info, InfoPurpose.isRisk(info) { Info(info, code: code, size: .after(style)) }
        }
    }
}

/// Explanations belong in help; a visible info control is reserved for consequential side effects.
enum InfoPurpose {
    static func isRisk(_ text: String) -> Bool {
        let value = text.lowercased()
        return ["interrupt", "restart", "stops ", "remove", "delete", "unattended", "sandbox", "cannot undo", "discard", "privacy", "signature", "permission", "overrid", "approve", "refused"].contains { value.contains($0) }
    }
}
