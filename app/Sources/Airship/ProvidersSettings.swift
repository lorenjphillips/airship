import SwiftUI

struct ProvidersSettings: View {
    @Environment(AirshipStore.self) var store
    var fixture: String? = nil
    @State private var providers: [ProviderRecord] = []
    @State private var host = ""
    @State private var identifier = ""
    @State private var name = ""
    @State private var baseURL = ""
    @State private var key = ""
    @State private var wireAPI = "responses"
    @State private var manualModels = ""
    @State private var busy = false
    @State private var failure: Envelope?
    @State private var command = ""
    @State private var message = ""

    var body: some View {
        Form {
            Section {
                APopup(value: host.isEmpty ? "This Mac" : store.label(host), items: store.hosts.map { id in
                    AMenuItem(store.label(id), id: id) { host = id; Task { await load() } }
                }, selected: host, help: "Provider credentials stay on this machine")
                if providers.isEmpty && !busy {
                    Text("No providers configured").foregroundStyle(P.text2)
                }
                ForEach(providers, id: \.id) { provider in
                    VStack(alignment: .leading, spacing: Space.x8) {
                        Text(provider.name ?? provider.id ?? "Provider").textStyle(.bodyMedium)
                        Text(provider.base_url ?? "").textStyle(.caption).foregroundStyle(P.text2).textSelection(.enabled)
                        Text(provider.key_present == true ? "Key saved on this machine" : "Key needed on this machine")
                            .textStyle(.caption).foregroundStyle(P.text2)
                        HStack(spacing: Space.x8) {
                            AButton("Test", kind: .secondary, size: .sm, help: "Send one models request") {
                                perform(["providers", "test", provider.id ?? ""], success: "Connection succeeded")
                            }
                            AButton("Fetch models", kind: .secondary, size: .sm, help: "Fetch models from this endpoint") {
                                perform(["providers", "models", provider.id ?? "", "--refresh"], success: "Models loaded")
                            }
                            AButton("Remove", kind: .destructive, size: .sm, help: "Remove provider configuration and this machine's key") {
                                perform(["providers", "rm", provider.id ?? ""], success: "Provider removed", controller: true)
                            }
                        }
                        ForEach(provider.models ?? []) { model in
                            HStack {
                                Text(model.id ?? "").textStyle(.mono)
                                Spacer()
                                AButton("Use model", kind: .quiet, size: .sm, help: "Use this model for new sessions on this machine") {
                                    perform(["models", "use", provider.wire_api == "anthropic" ? "claude" : "codex", model.id ?? "", "--provider", provider.id ?? ""], success: "Default model updated", controller: true)
                                }
                            }
                        }
                    }.padding(.vertical, Space.x8)
                }
            }
            Section("Add provider") {
                AField("ID", text: $identifier, placeholder: "endpoint", mono: true)
                AField("Name", text: $name, placeholder: "Display name")
                AField("Base URL", text: $baseURL, placeholder: wireAPI == "anthropic" ? "https://host.example" : "https://host.example/v1", mono: true)
                ALabelled("API key") {
                    ASecretField(text: $key)
                }
                ALabelled("Wire API") {
                    APopup(value: wireAPI == "responses" ? "OpenAI Responses" : "Anthropic Messages", items: ["responses", "anthropic"].map { value in
                        AMenuItem(value == "responses" ? "OpenAI Responses" : "Anthropic Messages", id: value) { wireAPI = value }
                    }, selected: wireAPI)
                }
                AField("Models", text: $manualModels, placeholder: "Optional model ids, separated by commas", mono: true)
                AButton("Save provider", kind: .primary, loading: busy, help: "Save the provider and send the key through stdin") { save() }
                    .disabled(identifier.isEmpty || name.isEmpty || baseURL.isEmpty || key.isEmpty || busy)
            }
            if let failure { ErrorBlock(message: failure.error?.message ?? "Provider command failed", hint: failure.error?.hint, command: command) }
            if !message.isEmpty { Text(message).textStyle(.caption).foregroundStyle(P.text2) }
        }
        .formStyle(.grouped)
        .disabled(busy)
        .task {
            host = store.inventory.first(where: \.isLocal)?.id ?? store.hosts.first ?? ""
            await load()
        }
        .onDisappear { key = "" }
    }

    private func load() async {
        let result = await store.cli.run(["providers", "ls"], host: host.isEmpty ? nil : host)
        providers = result.data(as: ProvidersList.self)?.providers ?? []
        if !result.succeeded { failure = result; command = "airship providers ls" }
        if let fixture, store.mock, let mock = store.cli as? MockCLI,
           let url = mock.fixtures?.appendingPathComponent(fixture + ".json"),
           let data = try? Data(contentsOf: url), let envelope = try? JSONDecoder().decode(Envelope.self, from: data) {
            providers = envelope.data(as: ProvidersList.self)?.providers ?? providers
            if !envelope.succeeded { failure = envelope; command = "airship providers test endpoint" }
        }
    }

    private func perform(_ args: [String], success: String, controller: Bool = false) {
        busy = true; failure = nil; message = ""
        let selectedHost = host
        Task {
            let argv = controller && !selectedHost.isEmpty ? args + ["--host", selectedHost] : args
            let result = await store.cli.run(argv, host: controller ? nil : selectedHost)
            command = "airship " + Shell.join(argv)
            if result.succeeded { message = success; await load() } else { failure = result }
            busy = false
        }
    }

    private func save() {
        var args = ["providers", "add", identifier, "--name", name, "--base-url", baseURL, "--wire-api", wireAPI, "--stdin"]
        for model in manualModels.split(separator: ",").map({ $0.trimmingCharacters(in: .whitespaces) }).filter({ !$0.isEmpty }) {
            args += ["--model", model]
        }
        if !host.isEmpty { args += ["--host", host] }
        let credential = key
        key = ""; failure = nil; message = ""; busy = true
        command = "airship " + Shell.join(args)
        Task {
            let result = await store.cli.runInput(args, host: nil, input: credential)
            if result.succeeded { message = "Provider saved"; await load() } else { failure = result }
            busy = false
        }
    }
}
