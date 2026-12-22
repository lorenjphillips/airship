import SwiftUI

struct TitleSettings: View {
    @Environment(AirshipStore.self) private var store
    @State private var mode = "local"
    @State private var busy = false
    @State private var supported = false
    @State private var failure: Envelope?
    private let choices = [("off", "Off"), ("local", "Local only")]
    var body: some View {
        VStack(alignment: .leading, spacing: Space.x8) {
            ASettingsRow("Conversation titles · " + store.label(store.localConnectionHost), info: "Local titles use conversation text on this host. They can contain private content. Notifications never include them. Generated requests are unavailable: no excerpts are sent to a model or provider. A saved Generated setting behaves as Local only.", alignment: .center) {
                APopup(value: choices.first(where: { $0.0 == mode })?.1 ?? "Local only", items: choices.map { value, label in
                    AMenuItem(label, id: value) { Task { await set(value) } }
                }, selected: mode, size: .sm).disabled(busy || !supported)
            }
            if let failure {
                ErrorBlock(message: failure.error?.message ?? "Title settings are unavailable on the local host", hint: failure.error?.hint ?? "Update the local Airship service and reopen Settings.", command: "airship " + Shell.join(CLIArgs.full(["config", "get", "titles.mode", "--resolved"], host: store.localConnectionHost)))
            }
        }
        .task {
            if store.mock { supported = true; return }
            let status = await store.cli.run(["status", "--brief"], host: store.localConnectionHost)
            guard status.succeeded, status.data?["hosts"]?.array?.contains(where: { $0["title_settings_supported"]?.bool == true }) == true else {
                failure = status.succeeded ? .local("unsupported", "Title settings require an updated Airship service on " + store.label(store.localConnectionHost)) : status
                return
            }
            let result = await store.cli.run(["config", "get", "titles.mode", "--resolved"], host: store.localConnectionHost)
            if result.succeeded, let value = result.data?["value"]?.string {
                mode = value == "generated" ? "local" : value
                supported = true
            } else { failure = result }
        }
    }
    private func set(_ value: String) async {
        if store.mock { mode = value; return }
        busy = true
        let result = await store.action(["config", "set", "titles.mode", value], host: store.localConnectionHost, silent: false)
        busy = false
        if result.succeeded { mode = value; failure = nil } else { failure = result }
    }
}
