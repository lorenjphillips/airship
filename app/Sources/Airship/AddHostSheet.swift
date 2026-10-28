import SwiftUI
import AppKit

struct AddHostSheet: View {
    @Environment(AirshipStore.self) private var store
    @Environment(\.dismiss) private var dismiss
    var previewState = ""
    @State private var runtime = "claude"
    @State private var hint = ""
    @State private var manual = false
    @State private var id = ""
    @State private var ssh = ""
    @State private var label = ""
    @State private var mode = PermissionMode.ask
    @State private var typed = ""
    @State private var checks: [Check] = []
    @State private var error: (message: String, hint: String?, command: String?)?
    @State private var busy = false
    @State private var copied = false
    @State private var added = false

    var body: some View {
        ASheet(added ? "Machine health · \(id)" : "Add a machine", width: .standard, busy: busy, onCancel: { dismiss() }) {
            if added {
                Text("Connected. Keep this machine ready for your agents.").textStyle(.small).foregroundStyle(P.text2)
                ForEach(Array(checks.enumerated()), id: \.offset) { _, check in CheckRow(check: check) }
            } else {
                VStack(alignment: .leading, spacing: 12) {
                    Text("Set up with an agent").textStyle(.heading)
                    Text("Your agent connects the machine and checks it with you. You approve the final add.").textStyle(.small).foregroundStyle(P.text2).fixedSize(horizontal: false, vertical: true)
                    ASegmented([ASegment("claude", "Claude Code"), ASegment("codex", "Codex")], selection: $runtime)
                    AField("Which machine?", text: $hint, placeholder: "Name or IP address · optional")
                    AButton(copied ? "Copied setup prompt" : "Copy setup prompt", kind: .quiet, size: .sm) { Task { await prepare(copy: true) } }.disabled(busy)
                    Text("Paste into Claude Code or Codex on either computer. It will guide you from there.").textStyle(.caption).foregroundStyle(P.text3).fixedSize(horizontal: false, vertical: true)
                }
                ADisclosure("Connect manually", isExpanded: $manual) { manualFields }
                if busy { Text("Preparing your setup…").textStyle(.small).foregroundStyle(P.text2) }
                if copied { Text("Prompt copied. No machine has been added.").textStyle(.caption).foregroundStyle(P.okFg) }
                if !checks.isEmpty { CheckList(checks: checks) }
            }
            if let error { ErrorBlock(message: error.message, hint: error.hint, command: error.command) }
        } footer: {
            if added {
                HStack {
                    AButton("Recheck", kind: .quiet, key: "⌘R") { Task { await recheck() } }.keyboardShortcut("r", modifiers: .command).disabled(busy)
                    Spacer()
                    AButton("Done", kind: .primary) { dismiss() }.keyboardShortcut(.return, modifiers: .command)
                }
            } else {
                ASheetActions(primary: manual ? "Add machine" : "Start setup", disabled: busy || (manual && !valid), loading: busy, disabledReason: manual ? disabledReason : nil, onCancel: { dismiss() }, onPrimary: { Task { if manual { await add() } else { await prepare(copy: false) } } })
            }
        }
        .onAppear { applyPreview() }
    }

    private var manualFields: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack(alignment: .top, spacing: 12) {
                AField("Host id", text: $id, placeholder: "box-b", mono: true, error: idError, info: "Lowercase letters, digits and hyphens · not all or auto")
                AField("SSH alias", text: $ssh, placeholder: "box-b", mono: true, info: "An alias from ~/.ssh/config · Airship deploys itself over it")
            }
            AField("Label", text: $label, placeholder: "Optional")
            VStack(alignment: .leading, spacing: 4) {
                ALabel("Permissions")
                ForEach(PermissionMode.allCases) { m in
                    ARadioRow(m.label, detail: m.explanation, info: m.risk, selected: mode == m, tint: m == .unattended ? P.warnFg : P.text) { mode = m; typed = "" }
                }
            }
            if mode != .ask { AField("Type \(id.isEmpty ? "the host id" : id) to confirm", text: $typed, placeholder: id, mono: true) }
        }
    }
    private var idValid: Bool { id.range(of: "^[a-z0-9][a-z0-9-]{0,31}$", options: .regularExpression) != nil && !["all", "auto"].contains(id) }
    private var idError: String? { id.isEmpty || idValid ? nil : "Lowercase letters, digits and hyphens; not all or auto" }
    private var valid: Bool { idValid && !ssh.isEmpty && (mode == .ask || typed == id) }
    private var disabledReason: String? {
        if !idValid { return "Enter a valid host id" }
        if ssh.isEmpty { return "Enter the SSH alias" }
        if mode != .ask && typed != id { return "Type \(id) to confirm \(mode.label)" }
        return nil
    }
    private func prepare(copy: Bool) async {
        guard !busy else { return }
        busy = true; error = nil
        defer { busy = false }
        let result = await store.machineBrief(runtime: runtime, hint: hint)
        guard result.succeeded, let brief = result.data?["prompt"]?.string else {
            error = (result.error?.message ?? "Could not prepare setup", result.error?.hint ?? "Try again after checking the Airship CLI.", "airship " + Shell.join(["host", "setup-prompt", "--runtime", runtime])); return
        }
        if copy { copyText(brief); copied = true; return }
        if store.mock { copied = true; return }
        if let failure = await store.startMachineSetup(runtime: runtime, brief: brief) {
            error = (failure.error?.message ?? "Could not start setup", failure.error?.hint ?? "Check that the selected agent is installed and signed in on this Mac.", "airship " + Shell.join(store.pendingSession?.command ?? ["host", "setup-prompt", "--runtime", runtime])); return
        }
        store.sheet = nil; dismiss()
    }
    private func add() async {
        guard !busy, !store.mock else { return }
        busy = true; error = nil
        defer { busy = false }
        var args = ["host", "add", id, "--ssh", ssh, "--permissions", mode.rawValue]
        if !label.isEmpty { args += ["--label", label] }
        if mode != .ask { args += ["--confirm", "\(mode.rawValue) \(id)"] }
        let result = await store.action(args)
        checks = result.data?["check"]?.decode(CheckReport.self)?.checks ?? []
        if result.succeeded { added = true }
        else { store.toast = nil; error = (result.error?.message ?? "Could not add \(id)", result.error?.hint ?? "Check the connection and retry.", "airship " + Shell.join(args)) }
    }
    private func recheck() async {
        guard !busy else { return }
        busy = true; error = nil
        let result = await store.cli.run(["host", "check", id], host: nil, timeout: 120)
        if let report = result.data?["hosts"]?[id]?.decode(CheckReport.self) { checks = report.checks ?? [] }
        if !result.succeeded { error = (result.error?.message ?? "Could not recheck", result.error?.hint ?? "Check that the machine is awake.", "airship " + Shell.join(["host", "check", id, "--json"])) }
        busy = false
    }
    private func applyPreview() {
        guard store.mock else { return }
        switch previewState {
        case "codex": runtime = "codex"; hint = "box-b"
        case "manual": manual = true; id = "box-b"; ssh = "box-b"
        case "copied": copied = true
        case "working": busy = true
        case "error": error = ("Could not start setup", "Sign in to the selected agent on this Mac, then try again.", "claude auth login")
        case "health": added = true; id = "box-b"; checks = HostSetupPreview.checks
        default: break
        }
    }
}

/// Synthetic state only; preview never starts sessions or contacts a machine.
enum HostSetupPreview {
    static let checks = [
        Check(id: "ssh", level: "pass", title: "Secure connection", detail: "box-b"),
        Check(id: "python", level: "pass", title: "Python 3.12 or newer", detail: "3.12.8"),
        Check(id: "tmux", level: "pass", title: "tmux 3.2 or newer", detail: "3.4"),
        Check(id: "runtime.claude.login", level: "pass", title: "Claude Code", detail: "Signed in"),
        Check(id: "runtime.codex", level: "warn", title: "Codex is not installed", remedy: "Optional: install Codex on this machine if you want to use it.")
    ]
    static var currentDecision: Decision { var value = decision; value.created = Date().timeIntervalSince1970 - 60; return value }
    static let decision = Decision(id: "d-012345abcdef", host: "studio", asker: Asker(kind: "unit", unit: "planner"), created: -60, status: "open", question: "Add box-b (ssh box-b)?", recommendation: "Add machine", options: ["Not now"], context: "Your machine is ready for review.", action: HostAction(kind: "host.add", host_id: "box-b", ssh: "box-b", check: CheckReport(verdict: "warn", checks: checks)))
}
