import AirshipMobileCore
import SwiftUI

@MainActor
struct ConnectView: View {
    let store: MobileStore
    @State private var address = ""
    @State private var token = ""

    private var connecting: Bool { store.phase == .connecting }

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 24) {
                    AirshipLockup().padding(.bottom, 8)
                    Text("Connect to Airship").font(.largeTitle.weight(.semibold)).accessibilityAddTraits(.isHeader)
                    VStack(alignment: .leading, spacing: 16) {
                        VStack(alignment: .leading, spacing: 6) {
                            Text("Server").font(.subheadline.weight(.medium))
                            TextField("https://controller.example", text: $address)
                                .keyboardType(.URL).textContentType(.URL)
                                .textInputAutocapitalization(.never).autocorrectionDisabled()
                                .textFieldStyle(.roundedBorder)
                                .accessibilityLabel("HTTPS server address")
                        }
                        VStack(alignment: .leading, spacing: 6) {
                            Text("Token").font(.subheadline.weight(.medium))
                            SecureField("Bearer token", text: $token)
                                .textInputAutocapitalization(.never).autocorrectionDisabled()
                                .textFieldStyle(.roundedBorder).submitLabel(.go)
                                .onSubmit { connect() }
                                .accessibilityLabel("Bearer token")
                        }
                    }
                    .disabled(connecting)
                    if let issue = store.connectionError { IssueView(issue: issue) }
                    Button(action: connect) {
                        Group {
                            if connecting { BusyLabel(text: "Connecting…") }
                            else { Text("Connect") }
                        }
                        .frame(maxWidth: .infinity, minHeight: 44)
                    }
                    .buttonStyle(.borderedProminent)
                    .foregroundStyle(MobilePalette.onAccent)
                    .disabled(connecting || address.isEmpty || token.isEmpty)
                    Button("Try demo") { Task { token = ""; await store.startDemo() } }
                        .frame(maxWidth: .infinity, minHeight: 44).disabled(connecting)
                    if store.hasSavedConnection {
                        VStack(alignment: .leading, spacing: 4) {
                            Button("Reconnect saved connection") { Task { await store.restore() } }
                                .frame(minHeight: 44).disabled(connecting)
                            Button("Forget saved connection", role: .destructive) { store.forgetSavedConnection() }
                                .frame(minHeight: 44).disabled(connecting)
                        }
                    }
                    DisclosureGroup("Connection help") {
                        Text("Use the HTTPS address and token from your Airship controller. If it uses Tailscale, connect Tailscale first.")
                            .font(.subheadline).foregroundStyle(MobilePalette.secondary).padding(.top, 8)
                    }
                    .font(.subheadline)
                }
                .padding(24)
                .frame(maxWidth: 520, alignment: .leading)
                .frame(maxWidth: .infinity)
            }
            .scrollDismissesKeyboard(.interactively)
            .background(MobilePalette.canvas)
        }
    }

    private func connect() {
        guard !connecting, !address.isEmpty, !token.isEmpty else { return }
        let submittedAddress = address, submittedToken = token
        Task {
            await store.connect(serverURL: submittedAddress, token: submittedToken)
            if store.isEstablished { token = "" }
        }
    }
}

@MainActor
struct ConnectionView: View {
    let store: MobileStore
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    LabeledContent("Server", value: store.originLabel)
                    LabeledContent("Status", value: store.phase.label)
                    if store.isDemo {
                        Toggle("Offline demo", isOn: Binding(get: { store.demoOffline }, set: { offline in
                            Task { await store.setDemoOffline(offline) }
                        }))
                    }
                }
                Section {
                    Button(store.isDemo ? "Leave demo" : "Disconnect", role: .destructive) {
                        store.disconnect()
                        dismiss()
                    }
                    .frame(minHeight: 44)
                } footer: {
                    Text(store.isDemo ? "Demo changes stay in memory." : "Disconnect forgets this connection on this device.")
                }
            }
            .navigationTitle("Connection")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .confirmationAction) { Button("Done") { dismiss() } } }
        }
        .presentationDetents([.medium, .large])
        .presentationDragIndicator(.visible)
    }
}
