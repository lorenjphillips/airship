import SwiftUI

enum ChatRhythm {
    static func gap(after kind: String?, before next: String?) -> CGFloat {
        let step = kind == "tool" || kind == "thinking"
        let nextStep = next == "tool" || next == "thinking"
        guard let next else { return Space.scaled(step ? 12 : 20) }
        if kind == "user" || next == "user" { return Space.scaled(24) }
        if kind == "notice" || next == "notice" { return Space.scaled(16) }
        if step && nextStep { return Space.scaled(6) }
        if step || nextStep { return Space.scaled(14) }
        return Space.scaled(18)
    }

    static func gaps(_ items: [ChatItem]) -> [String: CGFloat] {
        var result: [String: CGFloat] = [:]
        result.reserveCapacity(items.count)
        for (index, item) in items.enumerated() {
            result[item.id] = gap(after: item.event.kind, before: index + 1 < items.count ? items[index + 1].event.kind : nil)
        }
        return result
    }
}

struct PendingInputRow: View {
    let text: String
    let attachments: [String]
    let label: String
    var body: some View {
        VStack(alignment: .trailing, spacing: Space.x6) {
            VStack(alignment: .leading, spacing: Space.x6) {
                Text(text).font(.appSystem(size: 14)).lineSpacing(Space.scaled(4)).foregroundStyle(P.text2).textSelection(.enabled)
                if !attachments.isEmpty {
                    Text(attachments.joined(separator: ", ")).textStyle(.caption).foregroundStyle(P.text3).lineLimit(2)
                }
            }
            .padding(.horizontal, 16).padding(.vertical, 12)
            .overlay {
                RoundedRectangle(cornerRadius: 14, style: .continuous)
                    .strokeBorder(P.borderStrong, style: StrokeStyle(lineWidth: 1, dash: [4, 3]))
            }
            Text(label).textStyle(.caption).foregroundStyle(P.text3)
        }
        .padding(.leading, 64)
        .frame(maxWidth: .infinity, alignment: .trailing)
    }
}
