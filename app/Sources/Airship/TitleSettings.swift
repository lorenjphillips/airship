import SwiftUI

struct TitleSettings: View {
    @Environment(AirshipStore.self) private var store
    @State private var mode = "local"
    @State private var busy = false
    private let choices = [("off", "Off"), ("local", "Local only"), ("generated", "Generated")]
    var body: some View {
        ASettingsRow("Conversation titles", info: "Local titles appear instantly. Generated titles add a small model request on supported runtimes; other runtimes keep local titles.", alignment: .center) {
            APopup(value: choices.first(where: { $0.0 == mode })?.1 ?? "Local only", items: choices.map { value, label in
                AMenuItem(label, id: value) { Task { await set(value) } }
            }, selected: mode, size: .sm).disabled(busy)
        }
        .task {
            guard !store.mock else { return }
            let result = await store.cli.run(["config", "get", "titles.mode", "--resolved"], host: nil)
            if let value = result.data?["value"]?.string { mode = value }
        }
    }
    private func set(_ value: String) async {
        if store.mock { mode = value; return }
        busy = true
        let result = await store.action(["config", "set", "titles.mode", value], silent: true)
        busy = false
        if result.succeeded { mode = value }
    }
}
