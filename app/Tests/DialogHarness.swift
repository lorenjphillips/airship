import AppKit
import Foundation

/// Runs production Store, ChatSession and SessionLaunch with an injected CLI only.
private final class DialogRunner: CLIRunner, @unchecked Sendable {
    let path: String? = "/synthetic/airship"
    private let lock = NSLock()
    var delayDialog = false
    var dialogResult: Envelope = .success(.object(["blocked": .null]))
    private var recorded: [[String]] = []
    var calls: [[String]] { lock.withLock { recorded } }
    func run(_ args: [String], host: String?, timeout: TimeInterval?) async -> Envelope {
        lock.withLock { recorded.append(args) }
        if args.first == "config" {
            try? await Task.sleep(for: .milliseconds(30))
            return .success(.object(["config": .object(["defaults": .object(["orchestrator_runtime": .string("claude")])])]))
        }
        if args.prefix(2) == ["models", "ls"] { try? await Task.sleep(for: .milliseconds(400)); return .success() }
        if args.prefix(2) == ["models", "defaults"] { try? await Task.sleep(for: .milliseconds(200)); return .success() }
        if args.first == "start" {
            try? await Task.sleep(for: .milliseconds(40))
            return .success(.object(["unit": .object(["host": .string("box-a"), "name": .string("fresh"), "runtime": .string("claude"), "activity": .string("starting"), "dir": .string("/workspace")])]))
        }
        if args.first == "dialog" {
            if delayDialog { try? await Task.sleep(for: .milliseconds(80)) }
            return args.contains("--choose") ? .success() : dialogResult
        }
        if args.first == "transcript" { return .success(.object(["events": .array([])])) }
        return .success()
    }
    func spawnDetached(_ args: [String], host: String?, log: String) -> Envelope { preconditionFailure("No detached processes in this harness") }
}

@main struct DialogHarness {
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
        try await Task.sleep(for: .milliseconds(10))
        store.apply(.host(id: "box-a", status: HostStatus(id: "box-a", units: [clear]), ts: nil))
        await reading.value
        check(store.chat.dialog == nil, "Late dialog read cannot resurrect a cleared card")
        await store.chat.readDialog(target, blocked: blocked, store: store)
        check(store.chat.dialog == nil, "Stale read requested after clear cannot resurrect a card")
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
        store.beginNew("orchestrator", host: "box-a", folder: "/workspace")
        let launched = store.pendingSession!
        store.beginNew("orchestrator", host: "box-a", folder: "/workspace")
        check(store.pendingSession === launched, "Two New clicks share one queued start")
        for _ in 0..<100 where store.sessions[target.id] == nil { try await Task.sleep(for: .milliseconds(5)) }
        check(store.terminal == target && !launched.busy, "Returned unit opens Chat")
        check(runner.calls.filter { $0.first == "start" }.count == 1, "One CLI start")
        check(launched.timings.first(where: { $0.step == "chat.open" })!.at.timeIntervalSince(launched.timings.first!.at) < 0.3, "Roster reads cannot delay configured launch")
        store.apply(.host(id: "box-a", status: HostStatus(id: "box-a", units: [clear]), ts: nil))
        check(launched.timings.contains { $0.step == "idle.observed" }, "Feed records first idle")
        try await Task.sleep(for: .milliseconds(450))
        let timingRows = launched.timings.map { ["step": $0.step, "timestamp": ISO8601DateFormatter().string(from: $0.at), "elapsed_ms": $0.at.timeIntervalSince(launched.timings[0].at) * 1000] as [String: Any] }
        if CommandLine.arguments.count > 1 {
            try JSONSerialization.data(withJSONObject: timingRows, options: [.prettyPrinted, .sortedKeys]).write(to: URL(fileURLWithPath: CommandLine.arguments[1]))
        }
        let mock = AirshipStore(env: ["AIRSHIP_MOCK": "1"], preferences: prefs)
        mock.beginNew(); await mock.startSession(SessionLaunch(CreateState()), resolve: true)
        check((mock.cli as? MockCLI)?.calls.isEmpty == true, "Mock never starts a unit")
        print("Dialog harness: \(checks) assertions passed; configured launch \(Int(launched.timings.first(where: { $0.step == "chat.open" })!.at.timeIntervalSince(launched.timings[0].at) * 1000)) ms with a 400 ms optional roster")
    }
}
