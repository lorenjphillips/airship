import Foundation

@MainActor private final class ReliabilityRunner: CLIRunner {
    nonisolated let path: String? = "/synthetic/airship"
    var calls: [[String]] = []
    var ready = false
    var failure: Envelope?
    var suspendedSend: CheckedContinuation<Envelope, Never>?
    var suspendSend = false
    var failModels = false
    var suspendInventory = false
    var inventoryReads: [CheckedContinuation<Envelope, Never>] = []
    func run(_ args: [String], host: String?, timeout: TimeInterval?) async -> Envelope {
        calls.append(args)
        switch args.prefix(2).joined(separator: " ") {
        case "version": return .success(.object(["version": .string("1.0.0"), "schema": .string(Schema.id)]))
        case "service status": return .success(.object(["running": .bool(ready), "ready": .bool(ready), "host": .string("box-a")]))
        case "service ensure": return failure ?? .success(.object(["running": .bool(true), "ready": .bool(true), "host": .string("box-a")]))
        case "host ls":
            if suspendInventory { return await withCheckedContinuation { inventoryReads.append($0) } }
            return .success(.object(["hosts": .array([.object(["id": .string("box-a"), "local": .bool(true)])])]))
        default:
            if args.first == "models", failModels { return .local("unreachable", "Models unavailable") }
            if args.first == "send", suspendSend {
                return await withCheckedContinuation { suspendedSend = $0 }
            }
            return .success()
        }
    }
    nonisolated func spawnDetached(_ args: [String], host: String?, log: String) -> Envelope { preconditionFailure("No detached process") }
}

@main struct ReliabilityHarness {
    @MainActor static func main() async throws {
        var checks = 0
        func check(_ value: @autoclosure () -> Bool, _ label: String) { precondition(value(), label); checks += 1 }
        let suite = "reliability-" + UUID().uuidString
        let preferences = UserDefaults(suiteName: suite)!
        defer { preferences.removePersistentDomain(forName: suite) }
        let runner = ReliabilityRunner()
        let store = AirshipStore(env: [:], runner: runner, preferences: preferences)
        check(store.onboarding == nil, "Cold launch must not flash setup before inspection")
        await store.launch()
        let commands = runner.calls.map { $0.prefix(2).joined(separator: " ") }
        check(commands.prefix(3).elementsEqual(["version", "service status", "service ensure"]), "Verify service before dependent startup reads")
        check(commands.firstIndex(of: "service ensure")! < commands.firstIndex(of: "doctor")!, "Ensure precedes doctor")
        runner.ready = true; runner.calls = []
        await store.launch()
        check(!runner.calls.contains { $0.prefix(2).elementsEqual(["service", "ensure"]) }, "Healthy service is never restarted")
        runner.ready = false; runner.failure = .local("caller_unverified", "Cannot verify this client")
        runner.calls = []; await store.launch()
        check(store.onboarding == nil && !runner.calls.contains { $0.first == "doctor" }, "Authentication failure never masquerades as missing setup")
        runner.failure = nil; runner.ready = true; await store.launch()
        runner.failModels = true
        _ = await store.roster("box-b")
        let failedReads = runner.calls.filter { $0.first == "models" }.count
        runner.failModels = false
        _ = await store.roster("box-b")
        check(runner.calls.filter { $0.first == "models" }.count == failedReads + 2, "Failed model reads must not cache an empty roster")
        store.toast = nil

        let offline = Envelope.local("service_unavailable", "Service connection was interrupted", hint: "Recheck connection")
        store.show(offline, args: ["status"], host: "box-b")
        store.apply(.host(id: "box-a", status: HostStatus(id: "box-a", reachable: true), ts: nil))
        check(store.toast != nil, "Unrelated machine cannot clear a connection warning")
        store.lastSeen["unseen-box"] = Date()
        check(store.isStale("unseen-box"), "Inventory presence cannot invent host readiness")
        store.apply(.beat(id: "box-b", ts: nil))
        check(store.toast != nil, "Heartbeat alone cannot clear a connection warning")
        store.apply(.host(id: "box-b", status: HostStatus(id: "box-b", reachable: true), ts: nil))
        check(store.toast == nil, "Authoritative same-host recovery clears safe-read warning")
        store.show(offline, args: ["send", "worker", "--text", "Exact text"], host: "box-b")
        store.apply(.host(id: "box-b", status: HostStatus(id: "box-b", reachable: true), ts: nil))
        check(store.toast?.command?.contains("send worker") == true, "Fresh frame never hides a failed action")
        let unknown = Envelope.local("operation_outcome_unknown", "Delivery unconfirmed", hint: "airship operation ls")
        store.show(unknown, args: ["answer", "decision", "--text", "Exact answer"], host: "box-b")
        store.show(offline, args: ["status"], host: "box-a")
        check(store.toast?.message == "Delivery unconfirmed", "Read failure cannot replace uncertain action recovery")
        store.apply(.hostError(id: "box-b", error: BriefError(code: "unreachable", message: "Disconnected", hint: "Recheck"), ts: nil))
        store.apply(.beat(id: "box-b", ts: nil))
        check(store.frames["box-b"]?.reachable == false, "A beat cannot invent host recovery")

        let target = TermTarget(host: "box-b", target: "fresh", title: "Fresh")
        store.openTerminal(target.host, target.target)
        check(ShellState.shared.shownKey(store) == RowID.unit(host: target.host, name: target.target).key, "Selected unit stays a unit during an omitted feed row")
        let session = SessionLaunch(CreateState(kind: "orchestrator", host: target.host))
        session.target = target; store.sessions[target.id] = session
        store.frames[target.host] = HostStatus(id: target.host, reachable: true, units: [Unit(name: target.target, role: "orchestrator", activity: "idle")])
        store.chat.keepFirstDraft("First exact text", target: target, store: store)
        runner.suspendSend = true
        let send = Task { await store.chat.sendFirst(target, text: "First exact text", store: store) }
        for _ in 0..<1000 { if runner.suspendedSend != nil { break }; await Task.yield() }
        check(runner.suspendedSend != nil, "First send reached controlled reply gate")
        store.chat.draft = "New text typed during send"
        store.openTerminal("box-a", "another")
        runner.suspendedSend?.resume(returning: unknown); runner.suspendedSend = nil
        await send.value
        store.openTerminal(target.host, target.target)
        check(store.chat.draft == "New text typed during send", "Failed first send preserves newer edits across selection")
        check(store.chat.sendFailure?.code == "operation_outcome_unknown", "Unknown first send remains explicit")
        store.apply(.host(id: target.host, status: HostStatus(id: target.host, reachable: true, units: []), ts: nil))
        check(store.canCompose(target), "An omitted selected row preserves the composer")
        check(!store.canSend(target), "An omitted selected row cannot authorize another send")
        check(store.chat.draft == "New text typed during send", "Omitted rows preserve exact draft text")
        let before = runner.calls.filter { $0.first == "send" }.count
        store.chat.send(target, store: store)
        await Task.yield()
        check(runner.calls.filter { $0.first == "send" }.count == before, "Uncertain first send cannot be resent")
        store.wake()
        store.apply(.host(id: target.host, status: HostStatus(id: target.host, reachable: true), ts: nil))
        check(runner.calls.filter { ["send", "answer", "start"].contains($0.first ?? "") }.count == before, "Wake and feed recovery never replay user input")
        store.shutdown()
        runner.suspendInventory = true
        let first = Task { await store.reloadInventory() }
        for _ in 0..<1000 { if runner.inventoryReads.count == 1 { break }; await Task.yield() }
        let second = Task { await store.reloadInventory() }
        for _ in 0..<1000 { if runner.inventoryReads.count == 2 { break }; await Task.yield() }
        check(runner.inventoryReads.count == 2, "Concurrent inventory reads reached controlled completions")
        runner.inventoryReads[1].resume(returning: .success(.object(["hosts": .array([.object(["id": .string("new-box")])])])))
        await second.value
        runner.inventoryReads[0].resume(returning: .success(.object(["hosts": .array([.object(["id": .string("old-box")])])])))
        await first.value
        check(store.inventory.first?.id == "new-box", "Older inventory cannot replace a newer read")
        runner.inventoryReads = []
        let shutdownRead = Task { await store.reloadInventory() }
        for _ in 0..<1000 { if !runner.inventoryReads.isEmpty { break }; await Task.yield() }
        check(runner.inventoryReads.count == 1, "Shutdown regression reached controlled read")
        store.shutdown()
        runner.inventoryReads[0].resume(returning: .success(.object(["hosts": .array([])])))
        await shutdownRead.value
        check(store.inventory.first?.id == "new-box", "Shutdown invalidates in-flight reads without erasing cached state")
        print("Reliability harness: \(checks) checks passed")
    }
}
