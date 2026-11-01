import SwiftUI

struct SavedDraftsSheet: View {
    @Environment(AirshipStore.self) private var store
    @Environment(\.dismiss) private var dismiss
    @State private var entries: [ConversationDrafts.Recovery] = []
    @State private var failure: String?

    var body: some View {
        ASheet("Saved Drafts", width: .wide, onCancel: { dismiss() }) {
            Text("Unsent drafts stay on this Mac when a conversation moves or closes. Choose an empty Chat composer to recover one.")
                .textStyle(.body).foregroundStyle(P.text2).fixedSize(horizontal: false, vertical: true)
            if entries.isEmpty {
                Text("No other saved drafts.").textStyle(.body).foregroundStyle(P.text3)
            }
            ForEach(entries) { entry in
                VStack(alignment: .leading, spacing: 8) {
                    HStack {
                        Text(entry.title).textStyle(.body).foregroundStyle(P.text)
                        Spacer()
                        Text(store.label(entry.host)).textStyle(.caption).foregroundStyle(P.text3)
                    }
                    Text(entry.draft.text.isEmpty ? "Attachment draft" : entry.draft.text)
                        .textStyle(.body).foregroundStyle(P.text2).lineLimit(5).textSelection(.enabled).help(entry.draft.text)
                    if let attachments = entry.draft.attachments, !attachments.isEmpty {
                        Text(attachments.map(\.name).joined(separator: ", ")).textStyle(.caption).foregroundStyle(P.text3)
                        if let host = store.terminal?.host, !entry.canRecover(on: host) {
                            Text("Attachments stay with \(store.label(entry.host)). Open an empty Chat composer on that host to recover this draft.")
                                .textStyle(.body).foregroundStyle(P.text2).fixedSize(horizontal: false, vertical: true)
                        }
                    }
                    AButton("Use in current draft", kind: .secondary, size: .sm) {
                        if store.chat.recoverDraft(entry, store: store) { dismiss() }
                        else { failure = "The source or destination draft changed. Close this sheet and reopen Saved Drafts." }
                    }.disabled(!store.chat.canRecoverDraft(entry, store: store))
                }.padding(12).background(P.surface, in: RoundedRectangle(cornerRadius: 8)).stroked(P.border, radius: 8)
            }
            if let failure { Text(failure).textStyle(.body).foregroundStyle(P.text2).fixedSize(horizontal: false, vertical: true) }
        } footer: {
            AButton("Done", kind: .secondary, key: Shortcuts.key(.sheetCancel)) { dismiss() }
        }
        .task { entries = store.chat.savedDrafts(store: store) }
    }
}
