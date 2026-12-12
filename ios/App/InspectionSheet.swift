import AirshipMobileCore
import SwiftUI

@MainActor
struct InspectionSheet: View {
    let inspection: Inspection
    var open: ((UnitReference) -> Void)?
    @Environment(\.dismiss) private var dismiss
    @State private var attempts = 0

    var body: some View {
        NavigationStack {
            List {
                Section {
                    Text(inspection.health).font(.headline)
                    if let failure = inspection.failure { Text(failure).foregroundStyle(MobilePalette.warning) }
                    if inspection.loading {
                        BusyLabel(text: "Refreshing…")
                    } else if inspection.canRetry {
                        Button(inspection.readsLane ? "Refresh lane result" : "Refresh this host",
                               systemImage: "arrow.clockwise") { attempts += 1 }
                    }
                    CopyChatText(label: "Copy diagnostic", text: inspection.diagnostic)
                }
                ForEach(Array(inspection.sections.enumerated()), id: \.offset) { _, section in
                    Section(section.title) {
                        ForEach(Array(section.fields.enumerated()), id: \.offset) { _, field in
                            VStack(alignment: .leading, spacing: 5) {
                                Text(field.label).font(.caption).foregroundStyle(MobilePalette.secondary)
                                if let url = field.url {
                                    Link(destination: url) { Text(verbatim: field.value) }
                                } else if let session = field.session, let open {
                                    Button { open(session) } label: {
                                        Label(field.value, systemImage: "text.bubble")
                                    }
                                } else {
                                    Text(verbatim: field.value).textSelection(.enabled)
                                    if field.copy { CopyChatText(label: "Copy " + field.label, text: field.value) }
                                }
                            }
                            .buttonStyle(.borderless)
                        }
                    }
                }
            }
            .navigationTitle(inspection.title)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .confirmationAction) { Button("Done") { dismiss() } } }
            .task(id: attempts) {
                if attempts > 0 || inspection.readsLane { await inspection.retry() }
            }
            .onDisappear { inspection.close() }
        }
    }
}
