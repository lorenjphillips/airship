import SwiftUI
import AppKit

enum InfoSize {
    case sm, md
    var ring: CGFloat { self == .sm ? 12 : 14 }
    var stroke: CGFloat { self == .sm ? 1 : 1.25 }
    static func after(_ style: AType) -> InfoSize {
        switch style {
        case .display, .title, .heading, .body, .bodyMedium: return .md
        default: return .sm
        }
    }
}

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
        .help(Shortcuts.help(code.map { "\(text)\n\($0)" } ?? text, .controlActivate))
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

struct APopoverBody<Content: View>: View {
    var maxWidth: CGFloat = 280
    @ViewBuilder let content: Content
    var body: some View {
        content
            .padding(.vertical, 10).padding(.horizontal, Space.x12)
            .frame(maxWidth: maxWidth, alignment: .leading)
            .fixedSize(horizontal: false, vertical: true)
            .modifier(APopoverChrome())
    }
}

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

enum InfoPurpose {
    static func isRisk(_ text: String) -> Bool {
        let value = text.lowercased()
        return ["interrupt", "restart", "stops ", "remove", "delete", "full access", "unattended", "sandbox", "cannot undo", "discard", "privacy", "signature", "permission", "overrid", "approve", "refused"].contains { value.contains($0) }
    }
}
