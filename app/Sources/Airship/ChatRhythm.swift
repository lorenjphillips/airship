import SwiftUI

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
