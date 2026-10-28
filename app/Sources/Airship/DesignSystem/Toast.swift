import SwiftUI

/// A trailing `sm` `quiet` action on a toast or banner.
struct AToastAction: Identifiable {
    let id: String
    let label: String
    var key: String? = nil
    let action: () -> Void
    init(_ label: String, key: String? = nil, action: @escaping () -> Void) { id = label; self.label = label; self.key = key; self.action = action }
}

/// `AToast(tone: .bad, message: "Move failed", hint: "…", command: "airship …", actions: […], onClose: …)` (§3.14):
/// `raised`, `r3`, `shadow.raised`, a 3 pt tone bar, one `small` line; errors add the hint and a `mono` command
/// with "Copy ⇧⌘C" (bound on the button). Actions are `sm` and show their 14 pt caps. Width min(480, column − 32).
struct AToast: View {
    var tone: Tone = .neutral
    let message: String
    var hint: String? = nil
    var command: String? = nil
    var actions: [AToastAction] = []
    var onClose: (() -> Void)? = nil

    var body: some View {
        HStack(alignment: .top, spacing: 0) {
            Rectangle().fill(P.tone(tone).dot).frame(width: 3)
            VStack(alignment: .leading, spacing: Space.x4) {
                HStack(alignment: .center, spacing: Space.x8) {
                    Text(message).textStyle(.small).foregroundStyle(P.text).lineLimit(2).layoutPriority(1)
                    Spacer(minLength: Space.x8)
                    HStack(spacing: Space.x8) {
                        ForEach(actions) { a in AButton(a.label, kind: .quiet, size: .sm, key: a.key, prominentKey: true, action: a.action) }
                        if let onClose { AIconButton(.close, help: "Dismiss  ⎋", action: onClose) }
                    }
                }
                if let hint { Text(hint).textStyle(.caption).foregroundStyle(P.text2).fixedSize(horizontal: false, vertical: true).textSelection(.enabled) }
                if let command {
                    HStack(alignment: .center, spacing: Space.x8) {
                        Text(command).textStyle(.mono).foregroundStyle(P.text).fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
                        Spacer(minLength: 0)
                        HStack(spacing: Space.x8) {
                            AButton("Copy", kind: .quiet, size: .sm, key: KeyCap.copyCommand) { copyText(command) }
                                .chord(KeyCap.copyCommand)
                        }
                    }
                }
            }
            .padding(.vertical, 10).padding(.leading, 9).padding(.trailing, Space.x8)
        }
        .frame(minWidth: 240, maxWidth: 480)
        .fixedSize(horizontal: false, vertical: true)
        .background(P.raised)
        .clipShape(RoundedRectangle(cornerRadius: Radius.r3, style: .continuous))
        .stroked(P.border, radius: Radius.r3)
        .elevation(.raised)
        .transition(Motion.toast)
        .accessibilityElement(children: .contain)
        .accessibilityLabel(message)
    }
}
