import SwiftUI
import AppKit

// MARK: Add a machine (§6.8)

struct AddHostSheet: View {
    @Environment(AirshipStore.self) var store
    @Environment(\.dismiss) var dismiss
    @State private var id = ""
    @State private var ssh = ""
    @State private var label = ""
    @State private var mode = PermissionMode.ask
    @State private var typed = ""
    @State private var checks: [Check] = []
    @State private var error: (message: String, hint: String?, command: String?)?
    @State private var busy = false

    var body: some View {
        // The standard width keeps every permission clause on one line (§6.8).
        ASheet("Add a machine", subtitle: "Reached over SSH · Airship installs itself there", width: .standard, busy: busy, onCancel: { dismiss() }) {
            HStack(alignment: .top, spacing: Space.x12) {
                AField("Host id", text: $id, placeholder: "box-a", mono: true, error: idError, info: "Lowercase letters, digits and hyphens · not `all` or `auto`")
                AField("SSH alias", text: $ssh, placeholder: "box-a", mono: true, info: "An alias from ~/.ssh/config · Airship deploys itself over it")
            }
            AField("Label", text: $label, placeholder: "Optional")
            VStack(alignment: .leading, spacing: Space.x4) {
                ALabel("Permissions", info: "What agents on this machine may do without asking. Asks first is the default; looser modes need the host id typed to confirm.")
                ForEach(PermissionMode.allCases) { m in
                    ARadioRow(m.label, detail: m.explanation, info: "What can go wrong: \(m.risk)", selected: mode == m,
                              mark: { PermissionMark(m.rawValue, showLabel: false) }) { mode = m; typed = "" }
                }
            }
            if mode != .ask {
                AField("Type \(id.isEmpty ? "the host id" : id) to confirm", text: $typed, placeholder: id, mono: true)
            }
            if !checks.isEmpty { CheckList(checks: checks) }
            if let error { ErrorBlock(message: error.message, hint: error.hint, command: error.command) }
        } footer: {
            ASheetActions(primary: "Add", disabled: !valid || busy, loading: busy, disabledReason: disabledReason, onCancel: { dismiss() }, onPrimary: { Task { await add() } })
        }
    }

    private var idValid: Bool { id.range(of: "^[a-z0-9][a-z0-9-]{0,31}$", options: .regularExpression) != nil && !["all", "auto"].contains(id) }
    private var idError: String? { id.isEmpty || idValid ? nil : "Lowercase letters, digits and hyphens; not all or auto" }
    private var valid: Bool { idValid && !ssh.isEmpty && (mode == .ask || typed == id) }
    private var disabledReason: String? {
        if id.isEmpty { return "Enter a host id" }
        if !idValid { return "The host id is not valid" }
        if ssh.isEmpty { return "Enter the SSH alias" }
        if mode != .ask && typed != id { return "Type \(id) to confirm \(mode.label)" }
        return nil
    }

    private func add() async {
        busy = true; error = nil
        var a = ["host", "add", id, "--ssh", ssh]
        if !label.isEmpty { a += ["--label", label] }
        a += ["--permissions", mode.rawValue]
        if mode != .ask { a += ["--confirm", "\(mode.rawValue) \(id)"] }
        let e = await store.action(a)
        checks = e.data?["check"]?.decode(CheckReport.self)?.checks ?? e.data(as: CheckReport.self)?.checks ?? []
        busy = false
        if e.succeeded { dismiss() } else {
            store.toast = nil   // errors stay in the sheet while it is open (§3.12)
            error = (e.error?.message ?? "Could not add \(id)", e.error?.hint, "airship " + Shell.join(a))
        }
    }
}
