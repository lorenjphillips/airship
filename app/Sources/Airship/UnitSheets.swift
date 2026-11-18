import SwiftUI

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

struct UnitTextSheet: View {
    @Environment(AirshipStore.self) var store
    @Environment(\.dismiss) var dismiss
    let host: String
    let unit: Unit
    let rename: Bool
    @State private var text = ""
    @State private var busy = false
    @State private var error: Envelope?
    @State private var message: UnitMessageDraft
    @MainActor init(host: String, unit: Unit, rename: Bool) {
        self.host = host; self.unit = unit; self.rename = rename
        _message = State(initialValue: UnitMessageDraft(host: host, unit: unit))
    }
    var body: some View {
        ASheet(rename ? "Rename \(unit.visibleTitle)" : "Send to \(unit.visibleTitle)", subtitle: store.label(host), width: .narrow, busy: rename ? busy : message.busy, onCancel: { dismiss() }) {
            if rename && !titleSupported { Text("Title editing requires an updated Airship service on " + store.label(host)).textStyle(.small) }
            if rename { AField("Title", text: $text, placeholder: unit.visibleTitle, selectAllOnFocus: true, autofocus: true, onSubmit: submit).disabled(!titleSupported) }
            else {
                if let receipt = message.receipt {
                    VStack(alignment: .leading, spacing: Space.x4) {
                        Text(receipt.text).textStyle(.small).textSelection(.enabled)
                        Text(message.receiptLabel ?? receipt.label).textStyle(.caption).foregroundStyle(P.text2)
                    }
                } else if let sending = message.sendingText {
                    VStack(alignment: .leading, spacing: Space.x4) {
                        Text(sending).textStyle(.small).textSelection(.enabled)
                        Text("Sending…").textStyle(.caption).foregroundStyle(P.text2)
                    }
                }
                ATextArea("Message", text: $message.text, placeholder: "What should it do next?", lines: 3...8)
                if let failure = message.failure { ErrorBlock(message: failure.error?.message ?? "Message was not sent", hint: failure.error?.hint, command: message.inspectCommand) }
                if message.receipt?.fenced == true {
                    AButton("Inspect message", kind: .quiet, size: .sm, loading: message.inspecting) { Task { await message.inspect(store: store) } }
                }
            }
            if rename, let error { ErrorBlock(message: error.error?.message ?? "Rename failed", hint: error.error?.hint, command: "airship " + Shell.join(CLIArgs.full(["title", unit.commandTarget] + (text.isEmpty ? ["--clear"] : [text]), host: host))) }
        } footer: {
            if rename { AButton("Use automatic title", kind: .quiet) { text = ""; submit() }.disabled(busy || !titleSupported) }
            ASheetActions(primary: rename ? "Rename" : "Send", disabled: rename ? text.isEmpty || busy || sameName || !titleSupported : !message.canSubmit, loading: rename ? busy : message.busy,
                          disabledReason: sameName ? "Same name" : rename ? "Type the new name" : message.receipt?.fenced == true ? "Inspect the previous message before sending again" : "Type a message", onCancel: { dismiss() }, onPrimary: submit)
        }
        .onAppear { if rename { text = unit.visibleTitle } else { message.load(store: store) } }
    }
    private var titleSupported: Bool { store.mock || unit.title_edit_supported == true }
    private var sameName: Bool { rename && text == unit.visibleTitle }
    private func submit() {
        if !rename {
            Task {
                await message.send(store: store)
                if message.failure == nil, message.receipt != nil, message.text.isEmpty { dismiss() }
            }
            return
        }
        guard !busy, !sameName, titleSupported else { return }
        busy = true
        Task {
            let e = await store.rename(unit, host: host, to: text, silent: false)
            busy = false
            if e.succeeded { dismiss() } else { error = e }
        }
    }
}
