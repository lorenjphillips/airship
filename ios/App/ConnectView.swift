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
                    if let guidance = store.guidance { Text(guidance.message).foregroundStyle(MobilePalette.secondary) }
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
                    if let issue = store.connectionError {
                        IssueView(issue: issue)
                        Diagnostics(store: store)
                    }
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
                    ConnectionHelp()
                    Text("Airship " + MobileStore.phoneVersion).font(.footnote).foregroundStyle(.secondary)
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

private struct ConnectionHelp: View {
    var body: some View {
        DisclosureGroup("Connection help") {
            VStack(alignment: .leading, spacing: 12) {
                Text("Ask the operator to run the mobile bridge on the controller behind a private HTTPS proxy. Join the same private network first, including Tailscale if used.")
                Text("Enter only the final HTTPS address, for example https://controller.example, without a path or login. Enter the mobile token separately.")
                Text("After a successful connection, Keychain saves the address and token on this device. Disconnect removes them and clears local drafts.")
                Text("In demo, open Workshop in Sessions or answer a sample question in Needs you. Try Offline demo in settings, then turn it off to reconnect.")
            }
            .font(.subheadline)
            .foregroundStyle(MobilePalette.secondary)
            .padding(.top, 8)
        }
    }
}

@MainActor
private struct Diagnostics: View {
    let store: MobileStore

    var body: some View {
        let report = store.connectionDiagnostics
        DisclosureGroup("Redacted diagnostics") {
            Text(verbatim: report).font(.footnote).textSelection(.enabled)
            CopyChatText(label: "Copy diagnostics", text: report)
        }
    }
}

@MainActor
struct ConnectionView: View {
    @Bindable var store: MobileStore
    @Environment(\.dismiss) private var dismiss
    @State private var confirmDemo = false

    var body: some View {
        @Bindable var preferences = store.preferences
        NavigationStack {
            Form {
                Section("Connection") {
                    LabeledContent("Server", value: store.originLabel)
                    LabeledContent("Status", value: store.phase.label)
                    if let updated = store.lastUpdated {
                        LabeledContent("Last update") { Text(updated, style: .relative) }
                    }
                    if let guidance = store.guidance { Text(guidance.message) }
                    if store.isDemo {
                        Toggle("Offline demo", isOn: Binding(get: { store.demoOffline }, set: { offline in
                            Task { await store.setDemoOffline(offline) }
                        }))
                        .disabled(store.isRefreshing)
                    }
                    if store.isRefreshing { BusyLabel(text: "Refreshing…") }
                    else if !store.demoOffline {
                        Button("Refresh connection") { Task { await store.refresh() } }
                    }
                }
                Section {
                    Picker("Appearance", selection: $preferences.appearance) {
                        ForEach(PhoneAppearance.allCases, id: \.self) { choice in
                            Text(choice.rawValue.capitalized).tag(choice)
                        }
                    }
                    Toggle("In-app alerts while active", isOn: $store.alertsEnabled)
                } header: {
                    Text("On this phone")
                } footer: {
                    Text("Alerts apply to this connection only. Disconnecting clears them.")
                }
                Section("Bridge access") {
                    Text(store.bridgeSummary)
                    DisclosureGroup("Optional features") {
                        ForEach(store.bridgeFeatures) { feature in
                            LabeledContent {
                                Text(feature.label)
                            } label: {
                                VStack(alignment: .leading) {
                                    Text(feature.title)
                                    Text(feature.id.rawValue).font(.caption).foregroundStyle(.secondary)
                                }
                            }
                        }
                    }
                }
                Section("About") {
                    LabeledContent("Version", value: MobileStore.phoneVersion)
                    Diagnostics(store: store)
                    ConnectionHelp()
                    if !store.isDemo {
                        Button("Try demo") { confirmDemo = true }
                            .disabled(store.isWriting)
                            .confirmationDialog("Switch to demo?", isPresented: $confirmDemo, titleVisibility: .visible) {
                                Button("Clear drafts and try demo", role: .destructive) {
                                    Task { await store.startDemo() }
                                }
                            } message: {
                                Text("This closes your session on this phone and clears drafts. Your connection stays in Keychain.")
                            }
                    }
                }
                Section {
                    Button(store.isDemo ? "Leave demo" : "Disconnect", role: .destructive) {
                        store.disconnect()
                        dismiss()
                    }
                    .frame(minHeight: 44)
                } footer: {
                    Text(store.isDemo ? "Demo changes stay in memory." : "Disconnect clears drafts and forgets this connection on this device.")
                }
            }
            .navigationTitle("Settings")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .confirmationAction) { Button("Done") { dismiss() } } }
        }
        .modifier(PhonePresentation(preferences: preferences))
        .presentationDragIndicator(.visible)
    }
}
