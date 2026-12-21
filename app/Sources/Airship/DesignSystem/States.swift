import SwiftUI

struct ErrorBlock: View {
    @Environment(\.aIncreasedContrast) private var increasedContrast
    let message: String
    var hint: String? = nil
    var command: String? = nil
    var retry: (() -> Void)? = nil
    var retryLabel = "Try again"
    var maxDetailHeight: CGFloat? = nil
    @State private var detailHeight: CGFloat?

    private var details: some View {
        VStack(alignment: .leading, spacing: Space.x6) {
            Text(message).textStyle(.small).foregroundStyle(P.badFg).fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
            if let hint { Text(hint).textStyle(.small).foregroundStyle(P.text2).fixedSize(horizontal: false, vertical: true).textSelection(.enabled) }
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: Space.x6) {
            if let maxDetailHeight {
                ScrollView {
                    details.frame(maxWidth: .infinity, alignment: .leading)
                        .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { detailHeight = $0 }
                }
                .frame(height: min(detailHeight ?? maxDetailHeight, maxDetailHeight))
                .scrollBounceBehavior(.basedOnSize)
            } else {
                details
            }
            if let command {
                HStack(spacing: Space.x8) {
                    Text(command).textStyle(.mono).foregroundStyle(P.text).fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
                    Spacer(minLength: 0)
                    AButton("Copy", kind: .quiet, size: .sm, key: KeyCap.copyCommand) { copyText(command) }
                        .chord(KeyCap.copyCommand)
                }
            }
            if let retry { AButton(retryLabel, kind: .secondary, size: .sm, action: retry).padding(.top, Space.x2) }
        }
        .padding(Space.x12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .stroked(increasedContrast ? P.badFg : P.badFg.opacity(0.4), radius: Radius.r3)
        .accessibilityElement(children: .contain)
        .accessibilityLabel("Error: \(message)")
    }
}

struct EmptyState<Content: View>: View {
    var inset: CGFloat = Space.x32
    var spacing: CGFloat = Space.x16
    @ViewBuilder var content: Content

    var body: some View {
        VStack(spacing: spacing) { content }
            .multilineTextAlignment(.center)
            .padding(.horizontal, inset)
            .padding(.vertical, Space.x16)
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .center)
    }
}

struct AEmptyAction: Identifiable {
    let id: String
    let label: String
    var key: String? = nil
    let action: () -> Void
    init(_ label: String, key: String? = nil, action: @escaping () -> Void) { id = label; self.label = label; self.key = key; self.action = action }
}

struct EmptyBlock: View {
    let title: String
    var detail: String? = nil
    var actions: [AEmptyAction] = []
    var inset = true

    var body: some View {
        EmptyState(inset: inset ? Space.gutter : 0, spacing: Space.x12) {
            VStack(spacing: Space.x4) {
                Text(title).textStyle(.heading).foregroundStyle(P.text).lineLimit(2)
                if let detail { Text(detail).textStyle(.small).foregroundStyle(P.text2).fixedSize(horizontal: false, vertical: true) }
            }
            if !actions.isEmpty {
                ViewThatFits(in: .horizontal) {
                    HStack(spacing: Space.controlGap) { buttons }
                    VStack(spacing: Space.controlGap) { buttons }
                }
            }
        }
    }
    private var buttons: some View {
        ForEach(actions.prefix(3)) { a in
            HStack(spacing: Space.x4) {
                AButton(a.label, kind: .secondary, size: .sm, action: a.action)
                if let key = a.key { KeyCap(key, compact: true) }
            }
        }
    }
}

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

struct ABanner: View {
    var tone: Tone = .warn
    let text: String
    var detail: String? = nil
    var info: String? = nil
    var actions: [AToastAction] = []
    var closeHelp = "Dismiss"
    var inset = true
    var onClose: (() -> Void)? = nil

    var body: some View {
        ViewThatFits(in: .horizontal) {
            HStack(spacing: Space.x8) { line; Spacer(minLength: Space.x8); buttons }
            VStack(alignment: .leading, spacing: Space.x6) {
                HStack(alignment: .top) { line; Spacer(minLength: 0); closeButton }
                HStack(spacing: Space.x4) { actionButtons }.padding(.leading, Space.x8)
            }
        }
        .padding(.vertical, 10).padding(.horizontal, Space.x12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(P.tone(tone).soft, in: RoundedRectangle(cornerRadius: Radius.r3, style: .continuous))
        .padding(.horizontal, inset ? Space.gutter : 0)
        .accessibilityElement(children: .contain)
        .accessibilityLabel(text)
    }
    private var line: some View {
        HStack(alignment: .top, spacing: Space.x8) {
            Circle().fill(P.tone(tone).dot).frame(width: 8, height: 8).frame(height: 18)
            VStack(alignment: .leading, spacing: 1) {
                HStack(spacing: Space.x4) {
                    Text(text).textStyle(.bodyMedium).foregroundStyle(P.text).lineLimit(1)
                    if let info { Info(info, size: .sm) }
                }
                if let detail { Text(detail).textStyle(.caption).foregroundStyle(P.text2).lineLimit(1) }
            }
        }
    }
    @ViewBuilder private var actionButtons: some View {
        ForEach(actions.prefix(2)) { a in AButton(a.label, kind: .quiet, size: .sm, key: a.key, action: a.action) }
    }
    @ViewBuilder private var closeButton: some View { if let onClose { AIconButton(.close, help: closeHelp, action: onClose) } }
    private var buttons: some View { HStack(spacing: Space.x4) { actionButtons; closeButton } }
}
