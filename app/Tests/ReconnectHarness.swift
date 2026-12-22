import AppKit

@MainActor private final class ReconnectRunner: CLIRunner {
    nonisolated let path: String? = "/usr/bin/true"
    var onHistory: (String) -> Void = { _ in }
    func run(_ args: [String], host: String?, timeout: TimeInterval?) async -> Envelope {
        if args.first == "history" { onHistory(host ?? "local") }
        return .success(.object(["records": .array([])]))
    }
    nonisolated func spawnDetached(_ args: [String], host: String?, log: String) -> Envelope { preconditionFailure("No detached process") }
}

@MainActor private final class ManualSleep {
    var asked: [Duration] = []
    private var pending: [CheckedContinuation<Void, Never>] = []
    func sleep(_ duration: Duration) async { asked.append(duration); await withCheckedContinuation { pending.append($0) } }
    func elapse() { let due = pending; pending = []; for continuation in due { continuation.resume() } }
}

@main struct ReconnectHarness {
    @MainActor static func main() async throws {
        _ = NSApplication.shared
        var checks = 0
        func check(_ value: @autoclosure () -> Bool, _ label: String) { precondition(value(), label); checks += 1 }
        func settle() async { try? await Task.sleep(for: .milliseconds(50)) }
        func status(_ host: String) -> HostStatus { HostStatus(id: host, reachable: true, units: [Unit(name: "worker", activity: "idle", unit_id: host + "-unit")]) }
        let hosts = ["box-a", "box-b", "box-c"]
        for visibleReturns in [true, false] {
            let runner = ReconnectRunner(), clock = ManualSleep()
            let store = AirshipStore(env: [:], runner: runner, feedsEnabled: true)
            store.reconnects.sleep = { await clock.sleep($0) }
            var order: [String] = []
            for host in hosts { store.apply(.host(id: host, status: status(host), ts: 1)) }
            store.openTerminal("box-a", "worker")
            await settle()
            for host in hosts { store.apply(.hostError(id: host, error: BriefError(code: "unreachable", message: "offline"), ts: 2)) }
            check(store.chat.ended && store.chat.command.isEmpty, "The visible conversation is disconnected")
            runner.onHistory = { host in
                if !store.chat.command.isEmpty, !order.contains("visible") { order.append("visible") }
                order.append(host)
            }
            for host in ["box-b", "box-c"] { store.apply(.host(id: host, status: status(host), ts: 3)) }
            await settle()
            check(order.isEmpty && clock.asked == [ReconnectQueue.grace], "Background hosts that answer first wait for the visible conversation")
            if visibleReturns {
                store.apply(.host(id: "box-a", status: status("box-a"), ts: 4))
                await settle()
                check(!store.chat.command.isEmpty && order.isEmpty, "The visible conversation reconnects before any background one")
            }
            var seen = 0
            for _ in 0..<(visibleReturns ? 3 : 2) {
                clock.elapse(); await settle()
                let reads = order.filter { $0 != "visible" }.count
                check(reads == seen + 1, "Background hosts reconnect one at a time")
                seen = reads
            }
            clock.elapse(); await settle()
            check(order == (visibleReturns ? ["visible", "box-b", "box-c", "box-a"] : ["box-b", "box-c"]), "Every host that returned reconnects once, even when the visible one stays away: \(order)")
            check(clock.asked.dropFirst().allSatisfy { $0 == ReconnectQueue.spacing }, "Background reconnects are spaced")
            store.shutdown()
        }

        let store = AirshipStore(env: [:], runner: ReconnectRunner(), feedsEnabled: true)
        defer { store.shutdown() }
        store.apply(.host(id: "box-a", status: status("box-a"), ts: 1))
        store.openTerminal("box-a", "worker")
        store.feedState(false)
        store.chat.close(); store.chat.ended = true
        store.feedState(true)
        await settle()
        check(!store.chat.command.isEmpty, "A conversation that ended with the status feed reconnects when the feed returns")
        print("Reconnect harness: \(checks) checks passed")
    }
}
