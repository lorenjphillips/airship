import SwiftUI

/// "Adopt as orchestrator" (§6.8): one line, the name, the host's permission line, "Adopt at idle" ⌘⏎.
struct AdoptSheet: View {
    @Environment(AirshipStore.self) var store
    @Environment(\.dismiss) var dismiss
    let host: String
    let pane: OtherPane
    @State private var name = ""
    @State private var error: Envelope?
    var body: some View {
        ASheet("Adopt \(pane.title) as orchestrator", subtitle: "\(pane.title) · \(store.label(host))", width: .narrow, onCancel: { dismiss() }) {
            HStack(spacing: Space.x4) {
                Text("Restarts this agent inside Airship at its next idle").textStyle(.small).foregroundStyle(P.text2)
                Info("Same conversation · anything typed but not sent stays put", size: .sm)
            }
            AField("Name", text: $name, placeholder: "planner", onSubmit: adopt)
            HStack(spacing: Space.x6) {
                Text("Runs on \(store.label(host))").textStyle(.small).foregroundStyle(P.text2)
                PermissionMark(store.permissions(host)?.mode)
            }
            if let error { ErrorBlock(message: error.error?.message ?? "Adopt failed", hint: error.error?.hint, command: "airship " + Shell.join(CLIArgs.full(argv, host: host))) }
        } footer: {
            ASheetActions(primary: "Adopt at idle", disabled: name.isEmpty, disabledReason: "Give it a name first", onCancel: { dismiss() }, onPrimary: adopt)
        }
    }
    private var argv: [String] { ["adopt", pane.paneRef, "--reparent", "--role", "orchestrator", "--as", name, "--wait", "14400"] }
    private func adopt() {
        guard !name.isEmpty else { return }
        let e = store.detach(argv, host: host)
        if e.succeeded { dismiss() } else { error = e }
    }
}

/// "Send to planner" (⌘⏎ sends, ⏎ is a newline) and "Rename planner" (field prefilled) (§6.8).
struct UnitTextSheet: View {
    @Environment(AirshipStore.self) var store
    @Environment(\.dismiss) var dismiss
    let host: String
    let unit: Unit
    let rename: Bool
    @State private var text = ""
    @State private var busy = false
    @State private var error: Envelope?
    var body: some View {
        ASheet(rename ? "Rename \(unit.displayName)" : "Send to \(unit.displayName)", subtitle: store.label(host), width: .narrow, busy: busy, onCancel: { dismiss() }) {
            // The prefilled name opens selected, so typing replaces it (§6.8).
            if rename { AField("Name", text: $text, placeholder: unit.displayName, selectAllOnFocus: true, autofocus: true, onSubmit: submit) }
            else { ATextArea("Message", text: $text, placeholder: "What should it do next?", lines: 3...8) }
            if let error { ErrorBlock(message: error.error?.message ?? "Rename failed", hint: error.error?.hint, command: "airship " + Shell.join(CLIArgs.full(["rename", unit.displayName, text], host: host))) }
        } footer: {
            // ⌘⏎ is never a no-op: renaming to the current name stays disabled (§6.8).
            ASheetActions(primary: rename ? "Rename" : "Send", disabled: text.isEmpty || busy || sameName, loading: busy,
                          disabledReason: sameName ? "Same name" : rename ? "Type the new name" : "Type a message", onCancel: { dismiss() }, onPrimary: submit)
        }
        .onAppear { if rename { text = unit.displayName } }
    }
    private var sameName: Bool { rename && text == unit.displayName }
    private func submit() {
        guard !text.isEmpty, !busy, !sameName else { return }
        busy = true
        Task {
            if rename {
                let e = await store.action(["rename", unit.displayName, text], host: host)
                busy = false
                if e.succeeded { dismiss() } else { error = e }
            } else {
                await store.send(host: host, unit: unit.displayName, text: text)
                busy = false; dismiss()
            }
        }
    }
}
