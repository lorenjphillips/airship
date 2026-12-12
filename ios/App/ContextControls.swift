import AirshipMobileCore
import SwiftUI

@MainActor
struct ContextControls: View {
    let store: MobileStore
    let source: ConversationReference
    let owner: UUID
    @State private var review: ContextReview?

    var body: some View {
        if let unit = store.unit(source.target) {
            DisclosureGroup("Context and nudges") {
                VStack(alignment: .leading, spacing: 10) {
                    Text(unit.refreshSummary())
                    ForEach(unit.contextActions, id: \.self) { action in
                        let reason = store.contextRestriction(action, for: source, owner: owner)
                        Button(action.label) { review = store.reviewContext(action, for: source, owner: owner) }
                            .disabled(reason != nil).frame(minHeight: 44)
                        if let reason { Text(reason).font(.caption).foregroundStyle(.secondary) }
                    }
                }.frame(maxWidth: .infinity, alignment: .leading)
            }
            .confirmationDialog("Review context change", isPresented: Binding(
                get: { review != nil && review == store.contextReview }, set: { if !$0 { review = nil } }
            ), titleVisibility: .visible, presenting: review) { item in
                Button(item.action.label) { Task { await store.confirmContext(item) } }
                Button("Cancel", role: .cancel) { store.cancelContext(item) }
            } message: { item in Text(item.summary) }
            WriteFeedback(store: store, key: .context(source.target))
        }
    }
}
