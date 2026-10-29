import SwiftUI
import AppKit

/// `AChip("checks pass", tone: .ok, hint: "…", url: …)` (§3.8): 18 h, `r1`, `captionMedium`, tone fill.
/// With `url` it gains a trailing 10 pt `external` glyph and opens in the browser. Max width 160, never wraps.
struct AChip: View {
    let text: String
    @Environment(\.aIncreasedContrast) private var increasedContrast
    var tone: Tone = .neutral
    var hint: String? = nil
    var url: URL? = nil
    var loading = false
    /// A chip that yields width to its neighbours (a move row's state chip truncates before the unit name).
    var flexible = false
    @State private var hover = false
    @FocusState private var focused: Bool

    init(_ text: String, tone: Tone = .neutral, hint: String? = nil, url: URL? = nil, loading: Bool = false, flexible: Bool = false) {
        self.text = text; self.tone = tone; self.hint = hint; self.url = url; self.loading = loading; self.flexible = flexible
    }

    var body: some View {
        let t = P.tone(tone)
        HStack(spacing: Space.x4) {
            if loading { ASpinner(size: 10, color: t.fg) }
            Text(text).textStyle(.captionMedium).lineLimit(1).truncationMode(.tail)
            if url != nil { GlyphView(glyph: .external, size: .sm, color: t.fg, lineWidth: 1.25).frame(width: 10, height: 10) }
        }
        .foregroundStyle(t.fg)
        .padding(.horizontal, Space.x6).frame(height: Space.scaled(18))
        .background(t.soft.opacity(url != nil && hover ? 0.8 : 1), in: RoundedRectangle(cornerRadius: Radius.r1, style: .continuous))
        .stroked(increasedContrast ? P.borderStrong : .clear, radius: Radius.r1)
        .frame(maxWidth: 160, alignment: .leading)
        .fixedSize(horizontal: !flexible, vertical: true)
        .help(hint ?? (url?.absoluteString ?? text))
        .onHover { hover = $0 }
        .onTapGesture { if let url { NSWorkspace.shared.open(url) } }
        .focusable(url != nil).focused($focused).focusEffectDisabled().focusRing(focused, radius: Radius.r1)
        .onKeyPress(.return) { guard let url else { return .ignored }; NSWorkspace.shared.open(url); return .handled }
        .accessibilityAddTraits(url == nil ? [] : .isLink)
        .accessibilityLabel(hint.map { "\(text), \($0)" } ?? text)
    }
}

/// `Badge(3)` (§3.9): a 16 h `badFg` pill with the count in `onBad`. Hidden at zero.
struct Badge: View {
    let count: Int
    init(_ count: Int) { self.count = count }
    var body: some View {
        if count > 0 {
            Text(count > 99 ? "99+" : "\(count)").textStyle(.captionMedium).foregroundStyle(P.onBad)
                .padding(.horizontal, 5).frame(minWidth: Space.x16, minHeight: Space.x16)
                .background(P.badFg, in: Capsule(style: .continuous))
                .accessibilityLabel("\(count) need you")
        }
    }
}

/// Chips in one row; beyond `limit` a neutral "+N" chip whose tooltip lists the rest.
struct AChipRow: View {
    struct Item: Identifiable { let id: String; let text: String; let tone: Tone; let hint: String?; let url: URL?
        init(_ text: String, tone: Tone = .neutral, hint: String? = nil, url: URL? = nil) { id = text; self.text = text; self.tone = tone; self.hint = hint; self.url = url }
    }
    let items: [Item]
    var limit = 3
    /// Inline mode (a unit row's second line): chips yield width and truncate instead of pushing the row wider.
    var compact = false
    var body: some View {
        HStack(spacing: Space.x4) {
            ForEach(items.prefix(limit)) { AChip($0.text, tone: $0.tone, hint: $0.hint, url: $0.url, flexible: compact) }
            if items.count > limit { AChip("+\(items.count - limit)", hint: items.dropFirst(limit).map(\.text).joined(separator: " · ")) }
        }
    }
}
