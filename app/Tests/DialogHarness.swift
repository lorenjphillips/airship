import AppKit
import Foundation

/// Runs production Store, ChatSession and SessionLaunch with an injected CLI only.
@MainActor private final class DialogRunner: CLIRunner {
    nonisolated let path: String? = "/synthetic/airship"
    var delayDialog = false
    var dialogResult: Envelope = .success(.object(["blocked": .null]))
    private var recorded: [[String]] = []
    var calls: [[String]] { recorded }
    var dialogRead: CheckedContinuation<Envelope, Never>?
    var rosterReads: [CheckedContinuation<Envelope, Never>] = []
    func run(_ args: [String], host: String?, timeout: TimeInterval?) async -> Envelope {
        recorded.append(args)
        if args.first == "config" {
            return .success(.object(["config": .object(["defaults": .object(["orchestrator_runtime": .string("claude")])])]))
        }
        if args.first == "models" { return await withCheckedContinuation { rosterReads.append($0) } }
        if args.first == "start" {
            return .success(.object(["unit": .object(["host": .string("box-a"), "name": .string("fresh"), "runtime": .string("claude"), "activity": .string("starting"), "dir": .string("/workspace")])]))
        }
        if args.first == "dialog" {
            if delayDialog { return await withCheckedContinuation { dialogRead = $0 } }
            return args.contains("--choose") ? .success() : dialogResult
        }
        if args.first == "transcript" { return .success(.object(["events": .array([])])) }
        return .success()
    }
    func spawnDetached(_ args: [String], host: String?, log: String) -> Envelope { preconditionFailure("No detached processes in this harness") }
}

@main struct DialogHarness {
    @MainActor static func settle(_ ready: () -> Bool) async {
        for _ in 0..<1000 {
            if ready() { return }
            await Task.yield()
        }
        precondition(ready(), "Synthetic action did not complete")
    }
    @MainActor static func main() async throws {
        _ = NSApplication.shared
        NSApp.setActivationPolicy(.prohibited)
        var checks = 0
        func check(_ value: @autoclosure () -> Bool, _ label: String) { precondition(value(), label); checks += 1 }
        let suite = "dialog-harness-" + UUID().uuidString
        let prefs = UserDefaults(suiteName: suite)!
        defer { prefs.removePersistentDomain(forName: suite) }
        let runner = DialogRunner()
        let store = AirshipStore(env: [:], runner: runner, preferences: prefs)
        let target = TermTarget(host: "box-a", target: "fresh", title: "fresh")
        let blocked = Blocked(kind: "permission", text: "Allow?", options: ["Yes", "No"], fingerprint: "synthetic")
        let unit = Unit(name: "fresh", host: "box-a", runtime: "claude", activity: "needs_you", blocked: blocked)
        store.frames["box-a"] = HostStatus(id: "box-a", units: [unit])
        store.terminal = target; store.chat.dialog = blocked
        await store.chooseDialog(host: "box-a", target: "fresh", blocked: blocked, choice: 1)
        check(store.chat.dialog == nil, "Answer clears Chat immediately")
        check(store.frames["box-a"]?.units?.first?.blocked == nil, "Answer clears inbox immediately")
        store.apply(.host(id: "box-a", status: HostStatus(id: "box-a", units: [unit]), ts: nil))
        check(store.chat.dialog == nil && store.units.first?.1.blocked == nil, "Frame in flight cannot resurrect answer")
        var clear = unit; clear.blocked = nil; clear.activity = "idle"
        store.apply(.host(id: "box-a", status: HostStatus(id: "box-a", units: [clear]), ts: nil))
        store.apply(.host(id: "box-a", status: HostStatus(id: "box-a", units: [unit]), ts: nil))
        check(store.units.first?.1.blocked != nil, "A new block after reconciliation remains visible")
        store.chat.dialog = blocked
        store.apply(.host(id: "box-a", status: HostStatus(id: "box-a", units: [clear]), ts: nil))
        check(store.chat.dialog == nil, "External answer clears from feed")
        store.frames["box-a"] = HostStatus(id: "box-a", units: [unit])
        runner.delayDialog = true
        runner.dialogResult = .success(.object(["blocked": .object(["kind": .string("permission"), "fingerprint": .string("synthetic")])]))
        let reading = Task { await store.chat.readDialog(target, blocked: blocked, store: store) }
        await settle { runner.dialogRead != nil }
        store.apply(.host(id: "box-a", status: HostStatus(id: "box-a", units: [clear]), ts: nil))
        runner.dialogRead?.resume(returning: runner.dialogResult); runner.dialogRead = nil
        await reading.value
        check(store.chat.dialog == nil, "Late dialog read cannot resurrect a cleared card")
        await store.chat.readDialog(target, blocked: blocked, store: store)
        check(store.chat.dialog == nil, "Stale read requested after clear cannot resurrect a card")
        store.frames["box-a"] = HostStatus(id: "box-a", units: [unit])
        store.chat.selectDraft(target, store: store); store.chat.draft = "Keep the composer"
        let modeRead = Task { await store.chat.readDialog(target, blocked: blocked, store: store) }
        await settle { runner.dialogRead != nil }
        store.chat.loading = true
        store.terminalModes[target.id] = true
        check(!store.chat.loading, "Terminal switch closes Chat synchronously")
        // Simulate a late read after a mode change, before SwiftUI's workspace task runs.
        store.chat.dialog = nil
        runner.dialogRead?.resume(returning: runner.dialogResult); runner.dialogRead = nil
        await modeRead.value
        check(store.chat.dialog == nil, "Terminal switch invalidates in-flight dialog reads synchronously")
        let readsBefore = runner.calls.count
        await store.chat.open(target, store: store)
        await store.chat.readDialog(target, blocked: blocked, store: store)
        check(runner.calls.count == readsBefore && !store.chat.loading, "Terminal mode cannot reopen Chat reads")
        check(store.chat.draft == "Keep the composer", "Mode changes preserve the composer")
        ShellActions.perform(.chatMode, store)
        check(store.terminalModes[target.id] == false, "Mode shortcut returns to Chat")
        ShellActions.perform(.chatMode, store)
        check(store.terminalModes[target.id] == true && store.chat.draft == "Keep the composer", "Repeated toggle keeps text")
        check(!runner.calls.dropFirst(readsBefore).contains { $0.first == "send" }, "Toggle never sends composer or terminal input")
        store.terminalModes[target.id] = false
        runner.delayDialog = false
        let pending = Decision(id: "d-late", host: "box-a", asker: Asker(kind: "unit", unit: "fresh"),
                               status: "delivery_unknown", question: "Proceed?", delivery_pending: true)
        store.apply(.host(id: "box-a", status: HostStatus(id: "box-a", units: [clear], decisions: [pending]), ts: nil))
        check(store.decisions.count == 1 && store.decisions[0].1.isDeliveryUnknown, "Pending confirmation remains fenced")
        await store.answer(pending, host: "box-a", accept: true)
        check(!runner.calls.contains { $0.first == "answer" }, "Pending answer cannot be typed again")
        var unknown = pending; unknown.delivery_pending = false
        store.apply(.host(id: "box-a", status: HostStatus(id: "box-a", units: [clear], decisions: [unknown]), ts: nil))
        check(store.decisions.count == 1, "Missing confirmation retains Check Terminal card")
        store.apply(.host(id: "box-a", status: HostStatus(id: "box-a", units: [clear], decisions: []), ts: nil))
        check(store.decisions.isEmpty, "Reconciled status removes Check Terminal card")
        store.closeTerminal(); ShellState.shared.selection = nil
        store.beginNew(host: "box-a", folder: "/workspace")
        let launched = store.pendingSession!
        store.beginNew(host: "box-a", folder: "/workspace")
        check(store.pendingSession === launched, "Two New clicks share one draft")
        check(!runner.calls.contains { $0.first == "start" }, "New makes zero starts")
        launched.text = "Review the project"
        let began = Date()
        await store.launchDraft(launched)
        check(store.terminal == target && !launched.busy, "Returned unit opens Chat")
        check(runner.calls.filter { $0.first == "start" }.count == 1, "One CLI start")
        check(runner.calls.first { $0.first == "start" }?.contains("Review the project") == true && !runner.calls.contains { $0.first == "send" && $0.contains("Review the project") }, "The first message travels with start")
        if CommandLine.arguments.count > 1 {
            let rows = [["step": "chat.open", "elapsed_ms": Date().timeIntervalSince(began) * 1000] as [String: Any]]
            try JSONSerialization.data(withJSONObject: rows, options: [.prettyPrinted, .sortedKeys]).write(to: URL(fileURLWithPath: CommandLine.arguments[1]))
        }
        let mock = AirshipStore(env: ["AIRSHIP_MOCK": "1"], preferences: prefs)
        let saved = prefs.dictionaryRepresentation().keys.sorted()
        mock.beginNew()
        mock.pendingSession?.text = "Synthetic"
        mock.saveNewDraft(mock.pendingSession)
        check(prefs.dictionaryRepresentation().keys.sorted() == saved, "Mock drafts never reach preferences")
        print("Dialog harness: \(checks) assertions passed")
    }
}
