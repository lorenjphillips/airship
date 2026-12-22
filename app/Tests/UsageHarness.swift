import Foundation

@MainActor private final class UsageRunner: CLIRunner {
    nonisolated let path: String? = nil
    var calls: [String] = []
    var responses: [String: Envelope] = [:]
    var held: [String: CheckedContinuation<Void, Never>] = [:]
    var waiting: [CheckedContinuation<Void, Never>] = []
    var slow: Set<String> = []
    func run(_ args: [String], host: String?, timeout: TimeInterval?) async -> Envelope {
        let key = CLIArgs.command(args) + "|" + (host ?? "")
        calls.append(key)
        if slow.contains(host ?? "") { await withCheckedContinuation { if let earlier = held.updateValue($0, forKey: key) { waiting.append(earlier) } } }
        return responses[key] ?? .local("unreachable", "host did not answer", hint: "Check the connection.")
    }
    func release() { (Array(held.values) + waiting).forEach { $0.resume() }; held = [:]; waiting = [] }
    nonisolated func spawnDetached(_ args: [String], host: String?, log: String) -> Envelope { preconditionFailure("No detached jobs") }
}

@main struct UsageHarness {
    static let now: Double = 1_794_800_000

    static func check(_ condition: Bool, _ message: String) { if !condition { fatalError(message) } }

    @MainActor static func main() async throws {
        check(UsageFormat.span(7800) == "2h 10m", "hours and minutes")
        check(UsageFormat.span(4 * 86400 + 3 * 3600 + 120) == "4d 3h", "days and hours")
        check(UsageFormat.span(720) == "12m" && UsageFormat.span(20) == "under 1m" && UsageFormat.span(7200) == "2h", "short spans")
        check(UsageFormat.window(minutes: 300, id: "5h") == "5-hour" && UsageFormat.window(minutes: nil, id: "7d") == "Weekly", "window names")
        check(UsageFormat.window(minutes: nil, id: nil) == "Limit" && UsageFormat.plan("max") == "Max", "fallback names")

        let data = try Data(contentsOf: URL(fileURLWithPath: CommandLine.arguments[1]))
        var envelope = try JSONDecoder().decode(Envelope.self, from: data)
        envelope.data = envelope.data.map { Fixtures.relativize($0, now: now) }
        let rows = envelope.data(as: AccountsData.self)?.accounts ?? []
        var snapshot = LaunchSnapshot()
        snapshot.hosts = [LaunchHost(host: "studio", reachable: true), LaunchHost(host: "box-a", reachable: false)]
        snapshot.accounts = ["studio": rows, "box-a": Array(rows.prefix(1))]
        let accounts = UsageSummary.accounts(snapshot, hosts: ["studio", "box-a"])
        check(accounts.count == rows.count + 1, "every account on every machine is listed")
        check(accounts.prefix(2).allSatisfy { $0.runtime == "claude" } && accounts[0].name == "default", "claude first, default first")
        check(accounts[0].plan == "Max" && accounts[0].email == "person@example.com", "plan and identity")
        check(accounts[0].note(at: now) == .exhausted, "exhausted account")
        check(accounts[0].windows[0].label == "5-hour" && accounts[0].windows[0].detail(at: now) == "resets in 1h 30m", "reset countdown")
        check(accounts[0].hint(at: now, machine: "Studio")?.contains("resets in 1h 30m") == true, "exhausted hint names the reset")
        check(UsageSummary.title(accounts, at: now) == "Usage · 100%" && UsageSummary.nearLimit(accounts, at: now), "indicator")
        let spare = accounts.first { $0.name == "spare" }
        check(spare?.note(at: now) == .signedOut && spare?.hint(at: now, machine: "Studio")?.contains("Sign in") == true, "signed-out hint")
        check(accounts.last?.host == "box-a" && accounts.last?.note(at: now) == .unreachable, "unreachable machine keeps its last reading")
        check(accounts.last?.peak(at: now) == 100, "cached percent survives an unreachable machine")
        check(UsageSummary.accounts(snapshot, hosts: ["studio", "box-a"], unreachable: ["studio"])[1].note(at: now) == .unreachable, "feed marks a machine unreachable")

        let stale = PlanWindow(AccountWindow(id: "5h", used_percent: 61, resets_at: now + 7800, window_minutes: 300, observed_at: now - 7200, state: "fresh"), index: 0)
        check(stale.phase(at: now) == .stale && stale.percent(at: now) == 61, "old reading stays visible")
        check(stale.detail(at: now) == "resets in 2h 10m · read 2h ago", "stale detail")
        check(stale.phase(at: now - 7000) == .current, "freshness follows the clock")
        check(stale.phase(at: now + 7900) == .reset && stale.percent(at: now + 7900) == 0, "reset passes without a new frame")
        let aged = PlanAccount(id: "o", host: "studio", runtime: "claude", name: "work", signedIn: true, windows: [stale])
        check(UsageSummary.title([aged], at: now) == "Usage · 61% · 2h ago" && UsageSummary.title([aged], at: now - 7000) == "Usage · 61%", "an old peak is marked in the title")
        check(UsageSummary.title(accounts + [aged], at: now) == "Usage · 100%", "a current peak is not marked")
        func pulse(_ activity: String, limit: Bool = false) -> UsagePulse {
            UsagePulse(HostStatus(units: [Unit(id: "u", activity: activity, blocked: limit ? Blocked(kind: "limit") : nil)]))
        }
        check(pulse("idle").moved(from: pulse("working")) && UsagePulse(nil).moved(from: pulse("working")), "a finished turn asks for a read")
        check(pulse("needs_you", limit: true).moved(from: pulse("needs_you")), "a limit block asks for a read")
        check(!pulse("working").moved(from: pulse("idle")) && !pulse("idle", limit: true).moved(from: pulse("idle", limit: true)), "a quiet frame asks for nothing")
        let legacy = PlanWindow(AccountWindow(id: "7d", used_percent: 40, resets_at: now + 86400), index: 0)
        check(legacy.phase(at: now) == .current && legacy.label == "Weekly" && legacy.detail(at: now) == "resets in 1d", "older services omit freshness")
        let unknown = PlanWindow(AccountWindow(id: "5h", used_percent: nil), index: 0)
        check(unknown.phase(at: now) == .unknown && unknown.percent(at: now) == nil && unknown.detail(at: now) == "no reading yet", "unknown reading")
        let quiet = PlanAccount(id: "a", host: "studio", runtime: "claude", name: "work", signedIn: true, windows: [])
        check(quiet.note(at: now) == .noReading && UsageSummary.title([quiet], at: now) == "Usage", "no reading")
        var partial = AccountsData(accounts: rows, complete: false)
        partial.accounts?[0].windows = []; partial.accounts?[0].exhausted_until = nil
        var kept = snapshot
        kept.merge(accounts: partial, host: "studio", at: now)
        check(kept.accounts["studio"] == rows, "an incomplete reading keeps the cached windows")
        partial.accounts?[0].windows = [AccountWindow(id: "7d", used_percent: 62, resets_at: now + 300_000)]
        kept.merge(accounts: partial, host: "studio", at: now)
        check(kept.accounts["studio"]?[0].windows?.count == 2 && kept.accounts["studio"]?[0].exhausted(at: now) == true, "a restored full window keeps its limit")
        kept.merge(accounts: partial, host: "studio", at: now + 5400)
        check(kept.accounts["studio"]?[0].exhausted_until == nil, "a restored window past its reset sets no limit")
        partial.accounts?[0].windows = [AccountWindow(id: "5h", used_percent: 3, resets_at: now + 18000, observed_at: now)]
        kept = snapshot
        kept.merge(accounts: partial, host: "studio", at: now)
        check(kept.accounts["studio"]?[0].exhausted(at: now) == false, "a fresh window replaces the limit it caused")
        partial.accounts?[0].windows = [AccountWindow(id: "5h", used_percent: 100, resets_at: now + 7200, observed_at: now - 600)]
        partial.accounts?[0].exhausted_until = now + 7200
        kept.merge(accounts: partial, host: "studio", at: now)
        check(kept.accounts["studio"]?[0].usedPercent != 100 && kept.accounts["studio"]?[0].exhausted(at: now) == false, "an older full window sets no limit")
        partial.accounts?[0].windows = [AccountWindow(id: "5h", used_percent: 80, resets_at: now + 5400, observed_at: now - 86400)]
        partial.accounts?[0].exhausted_until = nil
        kept = snapshot
        kept.merge(accounts: partial, host: "studio", at: now)
        check(kept.accounts["studio"]?[0].usedPercent == 100 && kept.accounts["studio"]?[0].exhausted(at: now) == true, "an older window does not replace a newer limit")
        kept.accounts["studio"]?[0].windows = [AccountWindow(id: "5h", used_percent: 99, resets_at: now + 5400, observed_at: now)]
        partial.accounts?[0].windows = [AccountWindow(id: "7d", used_percent: 62, resets_at: now + 300_000, observed_at: now)]
        kept.merge(accounts: partial, host: "studio", at: now)
        check(kept.accounts["studio"]?[0].exhausted(at: now) == true, "a limit no window explains is kept")
        kept.merge(accounts: partial, host: "studio", at: now + 5400)
        check(kept.accounts["studio"]?[0].exhausted_until == nil, "an unexplained limit ends when it expires")
        partial.accounts?[0].windows = []
        partial.complete = nil
        kept.merge(accounts: partial, host: "studio")
        check(kept.accounts["studio"]?[0].windows == [], "a complete reading replaces them")

        let runner = UsageRunner()
        let catalog = LaunchCatalog(cache: nil)
        var seeded = LaunchSnapshot()
        seeded.accounts = ["slow": Array(rows.prefix(2)), "dead": Array(rows.prefix(1))]
        catalog.replace(seeded, persist: false)
        runner.slow = ["slow"]
        runner.responses["accounts ls|studio"] = .success(envelope.data ?? .object([:]), command: "accounts ls")
        let board = UsageBoard()
        board.readAccounts(runner: runner, catalog: catalog, hosts: ["slow", "studio", "dead"])
        for _ in 0..<200 where !(board.reading == ["slow"]) { await Task.yield() }
        check(board.reading == ["slow"], "a slow machine does not hold the others")
        check(catalog.snapshot.accounts["studio"]?.count == rows.count, "answered machine is merged at once")
        check(catalog.snapshot.accounts["dead"]?.count == 1 && catalog.snapshot.accounts["slow"]?.count == 2, "cached rows stay")
        check(board.failures["dead"]?.error?.hint == "Check the connection." && board.failures["studio"] == nil, "failure is kept with its hint")
        board.readAccounts(runner: runner, catalog: catalog, hosts: ["slow", "studio", "dead"])
        check(runner.calls.count == 3, "reads inside the floor interval are skipped")
        board.readAccounts(runner: runner, catalog: catalog, hosts: ["studio"], force: true)
        for _ in 0..<200 where runner.calls.count < 4 { await Task.yield() }
        check(runner.calls.count == 4, "refresh forces a read")
        runner.responses["usage|studio"] = .success(.object(["hosts": .array([.object(["id": .string("studio"), "tokens": .number(1200), "tokens_complete": .bool(true)])])]), command: "usage")
        board.readMachines(runner: runner, hosts: ["studio", "dead"])
        runner.held.values.forEach { $0.resume() }
        await board.settle()
        check(board.reading.isEmpty && board.machineReading.isEmpty, "reads settle")
        check(board.machines["studio"]?.tokens == 1200 && board.machineFailures["dead"] != nil, "machine usage is read per machine")
        let quick = UsageBoard(floor: 0.05), unread = LaunchCatalog(cache: nil)
        let before = runner.calls.count
        for _ in 0..<3 { quick.readAccounts(runner: runner, catalog: unread, hosts: ["studio"], follow: true) }
        check(runner.calls.count - before <= 1, "a change inside the floor waits")
        await quick.settle()
        check(runner.calls.count == before + 2, "changes inside the floor are read once when it ends")
        try await ownership(rows: rows, answer: envelope.data ?? .object([:]))
        print("usage: ok")
    }
    @MainActor static func ownership(rows: [RuntimeAccount], answer: JSONValue) async throws {
        func settle(_ done: () -> Bool) async { for _ in 0..<2000 where !done() { await Task.yield() } }
        let runner = UsageRunner()
        runner.responses["launch-options|"] = .success(.object(["hosts": .array(["studio", "dead"].map { .object(["host": .string($0), "reachable": .bool(true), "agents": .array([])]) })]), command: "launch-options")
        runner.responses["accounts ls|studio"] = .success(answer, command: "accounts ls")
        runner.responses["accounts ls|dead"] = .success(answer, command: "accounts ls")
        func reads(_ host: String) -> Int { runner.calls.filter { $0 == "accounts ls|" + host }.count }
        let catalog = LaunchCatalog(cache: nil), board = UsageBoard()
        runner.slow = ["studio"]
        catalog.refresh(runner: runner, inventory: ["studio", "dead"])
        await settle { runner.held["accounts ls|studio"] != nil }
        board.readAccounts(runner: runner, catalog: catalog, hosts: ["studio", "dead"])
        for _ in 0..<50 { await Task.yield() }
        check(reads("studio") == 1 && reads("dead") == 1, "launch reads each machine once")
        catalog.remember(LaunchTarget(host: "studio"))
        runner.responses["accounts ls|dead"] = .success(.object(["accounts": .array([])]), command: "accounts ls")
        board.readAccounts(runner: runner, catalog: catalog, hosts: ["dead"], force: true)
        await settle { catalog.snapshot.accounts["dead"] == [] }
        runner.held.removeValue(forKey: "accounts ls|studio")?.resume()
        await catalog.settle(); await board.settle()
        check(catalog.snapshot.accounts["dead"] == [] && catalog.snapshot.last?.host == "studio", "a catalog refresh keeps writes that landed while it waited")
        check(catalog.snapshot.accounts["studio"]?.count == rows.count && catalog.hosts.count == 2, "the refresh still lands")

        let returning = UsageBoard()
        returning.readAccounts(runner: runner, catalog: catalog, hosts: ["studio"], force: true)
        returning.readMachines(runner: runner, hosts: ["studio"])
        await settle { runner.held.count == 2 }
        returning.cancel()
        returning.readAccounts(runner: runner, catalog: catalog, hosts: ["studio"])
        returning.readMachines(runner: runner, hosts: ["studio"])
        check(returning.reading == ["studio"] && returning.machineReading == ["studio"], "a cancelled read does not hold the floor")
        await settle { runner.calls.filter { $0 == "usage|studio" }.count == 2 }
        runner.slow = []
        runner.release()
        await returning.settle()
        check(returning.reading.isEmpty && returning.failures.isEmpty, "the repeated read settles")

        guard case .object(var incomplete) = answer else { fatalError("accounts fixture is not an object") }
        incomplete["complete"] = .bool(false)
        runner.responses["accounts ls|studio"] = .success(.object(incomplete), command: "accounts ls")
        let retried = LaunchCatalog(cache: nil), since = Date(), before = reads("studio")
        _ = await retried.readAccounts(runner: runner, host: "studio", since: since)
        check(retried.snapshot.accounts["studio"]?.count == rows.count, "an incomplete read still shows its rows")
        runner.responses["accounts ls|studio"] = .success(answer, command: "accounts ls")
        for _ in 0..<2 { _ = await retried.readAccounts(runner: runner, host: "studio", since: since) }
        check(reads("studio") == before + 2, "an incomplete read is retried until one completes")
    }
}
