import SwiftUI

/// All setup content and host operations come from the CLI. Mock paths return before mutations.
@MainActor extension AirshipStore {
    func machineBrief(runtime: String, hint: String) async -> Envelope {
        var args = ["host", "setup-prompt", "--runtime", runtime]
        if !hint.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { args += ["--", hint] }
        return await cli.run(args)
    }

    func startMachineSetup(runtime: String, brief: String) async -> Envelope? {
        guard !mock else { return nil }
        let local = inventory.first(where: \.isLocal)?.id ?? "local"
        let draft = SessionLaunch(CreateState(kind: "orchestrator", host: local, runtime: runtime, cwd: "~", prompt: brief))
        pendingSession = draft
        terminal = nil
        await startSession(draft)
        if let target = draft.target {
            draft.markSubmitted()
            terminalModes[target.id] = false
        }
        return draft.failure
    }

    func approveMachine(_ decision: Decision) async -> Envelope {
        guard let id = decision.id else { return .local("decision_not_found", "Proposal has no id") }
        guard !machineApprovals.contains(id) else { return .local("not_ready", "Machine setup is already running") }
        guard !mock else { sheet = .hostHealth(decision.action?.host_id ?? "box-b"); return .success(command: "host approve") }
        machineApprovals.insert(id); machineApprovalFailures[id] = nil
        defer { machineApprovals.remove(id) }
        let args = ["host", "approve", id, "--operator"]
        let result = await cli.run(args, host: nil, timeout: 600)
        machineApprovalFailures[id] = result.succeeded ? nil : result
        refresh()
        await reloadInventory()
        if result.succeeded, let host = result.data?["host_id"]?.string {
            sheet = .hostHealth(host)
        }
        return result
    }
}

/// Health stays visible after an add, including every passing row and actionable remedies.
struct HostHealthSheet: View {
    @Environment(AirshipStore.self) private var store
    @Environment(\.dismiss) private var dismiss
    let host: String
    var preview = false
    @State var checks: [Check] = []
    @State private var busy = false
    @State private var failure: Envelope?
    var body: some View {
        ASheet("Machine health · \(host)", busy: busy, onCancel: { dismiss() }) {
            Text("Connected. Keep this machine ready for your agents.").textStyle(.small).foregroundStyle(P.text2)
            if busy && checks.isEmpty { LoadingBlock() }
            ForEach(Array(checks.enumerated()), id: \.offset) { _, check in CheckRow(check: check) }
            HostRuntimeSignIns(host: host)
            if let failure {
                ErrorBlock(message: failure.error?.message ?? "Could not check this machine", hint: failure.error?.hint ?? "Check that it is awake and connected, then recheck.", command: "airship host check " + Shell.join([host]) + " --json")
            }
        } footer: {
            HStack {
                AButton("Recheck", kind: .quiet, key: "⌘R") { Task { await recheck() } }.keyboardShortcut("r", modifiers: .command).disabled(busy)
                Spacer()
                AButton("Done", kind: .primary) { dismiss() }.keyboardShortcut(.return, modifiers: .command)
            }
        }
        .task { if !preview { await recheck() } }
    }
    private func recheck() async {
        guard !busy else { return }
        busy = true; failure = nil
        let result = await store.cli.run(["host", "check", host], host: nil, timeout: 120)
        if let report = result.data?["hosts"]?[host]?.decode(CheckReport.self) { checks = report.checks ?? [] }
        if !result.succeeded { failure = result }
        busy = false
    }
}
