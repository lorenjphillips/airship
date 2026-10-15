import SwiftUI

// Designed states (§3.15–3.16, §9): every list, card, sheet and pane has an explicit empty, loading and error state.

/// `ErrorBlock(message:, hint:, command:, retry:)`: 1px `badFg` 40 % outline, `r3`, 12 pt padding; the
/// envelope message in `badFg`, the hint in `text2`, a `mono` command with "Copy ⇧⌘C" (the chord is bound on
/// the button, so it fires inside a sheet too), optional "Try again".
struct ErrorBlock: View {
    let message: String
    var hint: String? = nil
    var command: String? = nil
    var retry: (() -> Void)? = nil
    var retryLabel = "Try again"

    var body: some View {
        VStack(alignment: .leading, spacing: Space.x6) {
            Text(message).textStyle(.small).foregroundStyle(P.badFg).fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
            if let hint { Text(hint).textStyle(.small).foregroundStyle(P.text2).fixedSize(horizontal: false, vertical: true).textSelection(.enabled) }
            if let command {
                HStack(spacing: Space.x8) {
                    Text(command).textStyle(.mono).foregroundStyle(P.text).lineLimit(1).truncationMode(.middle).textSelection(.enabled)
                    Spacer(minLength: 0)
                    AButton("Copy", kind: .quiet, size: .sm, key: KeyCap.copyCommand) { copyText(command) }
                        .chord(KeyCap.copyCommand)
                }
            }
            if let retry { AButton(retryLabel, kind: .secondary, size: .sm, action: retry).padding(.top, Space.x2) }
        }
        .padding(Space.x12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .stroked(P.badFg.opacity(0.4), radius: Radius.r3)
        .accessibilityElement(children: .contain)
        .accessibilityLabel("Error: \(message)")
    }
}

/// One action of an `EmptyBlock`: the first is `primary`, the rest `secondary`.
struct AEmptyAction: Identifiable {
    let id: String
    let label: String
    var key: String? = nil
    let action: () -> Void
    init(_ label: String, key: String? = nil, action: @escaping () -> Void) { id = label; self.label = label; self.key = key; self.action = action }
}

/// `EmptyBlock(title: "Nothing running", detail: "…", actions: […])`: left-aligned at the text edge; the text
/// measures 320 at most, the action row takes the column and lays its 1–3 `md` buttons in one row when they fit
/// (stacked below ~380 pt). `heading` title, one `small` `text2` line. No illustration.
struct EmptyBlock: View {
    let title: String
    var detail: String? = nil
    var actions: [AEmptyAction] = []
    var inset = true

    var body: some View {
        VStack(alignment: .leading, spacing: Space.x12) {
            VStack(alignment: .leading, spacing: Space.x4) {
                Text(title).textStyle(.heading).foregroundStyle(P.text).lineLimit(2)
                if let detail { Text(detail).textStyle(.small).foregroundStyle(P.text2).fixedSize(horizontal: false, vertical: true) }
            }
            .frame(maxWidth: 320, alignment: .leading)
            if !actions.isEmpty {
                ViewThatFits(in: .horizontal) {
                    HStack(spacing: Space.controlGap) { buttons }
                    VStack(alignment: .leading, spacing: Space.controlGap) { buttons }
                }
            }
        }
        .padding(.leading, inset ? Space.textEdge : 0).padding(.trailing, Space.gutter).padding(.vertical, Space.x16)
        .frame(maxWidth: .infinity, alignment: .leading)
    }
    private var buttons: some View {
        ForEach(Array(actions.prefix(3).enumerated()), id: \.element.id) { i, a in
            AButton(a.label, kind: i == 0 ? .primary : .secondary, key: a.key, action: a.action)
        }
    }
}

/// `LoadingBlock()`: three skeleton rows (`inset` bars, widths 60/40/50 %) pulsing, shown only after 300 ms.
/// Never a centred spinner for lists.
struct LoadingBlock: View {
    var rows: [CGFloat] = [0.6, 0.4, 0.5]
    var delay: TimeInterval = 0.3
    var inset = true
    @State private var visible = false
    @State private var dim = false
    var body: some View {
        VStack(alignment: .leading, spacing: Space.x12) {
            ForEach(Array(rows.enumerated()), id: \.offset) { _, w in
                GeometryReader { g in
                    RoundedRectangle(cornerRadius: Radius.r1, style: .continuous).fill(P.inset).frame(width: g.size.width * w, height: 12)
                }.frame(height: 12)
            }
        }
        .padding(.leading, inset ? Space.textEdge : 0).padding(.trailing, Space.gutter).padding(.vertical, Space.x12)
        .opacity(visible ? (dim ? 0.5 : 1) : 0)
        .task {
            try? await Task.sleep(for: .seconds(delay))
            guard !Task.isCancelled else { return }
            withAnimation(Motion.fast) { visible = true }
            withAnimation(Motion.pulse) { dim = true }
        }
        .accessibilityLabel("Loading")
    }
}

/// `ABanner(tone: .warn, text: "Evacuate this Mac?", info: "…", actions: […], onClose: …)` (§3.15): full width
/// inside the gutter, `warnSoft` / `accentSoft`, `r3`, one `small` line with up to two `sm` `quiet` actions.
struct ABanner: View {
    var tone: Tone = .warn
    let text: String
    var detail: String? = nil
    var info: String? = nil
    var actions: [AToastAction] = []
    /// The close button's tooltip, with its key when the banner owns one ("Dismiss  esc").
    var closeHelp = "Dismiss"
    var onClose: (() -> Void)? = nil

    var body: some View {
        let t = P.tone(tone)
        ViewThatFits(in: .horizontal) {
            HStack(spacing: Space.x8) { line; Spacer(minLength: Space.x8); buttons }
            VStack(alignment: .leading, spacing: Space.x6) { HStack { line; Spacer(minLength: 0); closeButton }; HStack(spacing: Space.x4) { actionButtons } }
        }
        .padding(.vertical, 10).padding(.horizontal, Space.x12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(t.soft, in: RoundedRectangle(cornerRadius: Radius.r3, style: .continuous))
        .padding(.horizontal, Space.gutter)
        .accessibilityElement(children: .contain)
        .accessibilityLabel(text)
    }
    /// The Info ring sits on the title's line, centred on it, whether or not a detail line follows.
    private var line: some View {
        VStack(alignment: .leading, spacing: 1) {
            HStack(spacing: Space.x4) {
                Text(text).textStyle(.small).foregroundStyle(tone == .info ? P.accentText : P.tone(tone).fg).lineLimit(1)
                if let info { Info(info, size: .sm) }
            }
            if let detail { Text(detail).textStyle(.caption).foregroundStyle(P.text2).lineLimit(1) }
        }
    }
    @ViewBuilder private var actionButtons: some View {
        ForEach(actions.prefix(2)) { a in AButton(a.label, kind: .quiet, size: .sm, key: a.key, action: a.action) }
    }
    @ViewBuilder private var closeButton: some View { if let onClose { AIconButton(.close, help: closeHelp, action: onClose) } }
    private var buttons: some View { HStack(spacing: Space.x4) { actionButtons; closeButton } }
}
