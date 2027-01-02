import AppKit
import Observation

private final class DataRunner: CLIRunner, @unchecked Sendable {
    let path: String? = "/synthetic/airship"
    private let lock = NSLock()
    private var recorded: [[String]] = []
    private var running = 0
    private var peak = 0
    var describe: (@MainActor () async -> Envelope)?
    var serviceDown = false
    var chosenMode = "ask"
    var partialHostSet = false
    var delay: UInt64 = 0
    private var gate: (count: Int, waiting: [CheckedContinuation<Void, Never>])?
    func holdUntil(_ count: Int) { lock.withLock { gate = (count, []) } }
    private func arrive() async {
        await withCheckedContinuation { continuation in
            let ready = lock.withLock { () -> [CheckedContinuation<Void, Never>] in
                guard var held = gate else { return [continuation] }
                held.waiting.append(continuation)
                gate = held.waiting.count < held.count ? held : nil
                return gate == nil ? held.waiting : []
            }
            ready.forEach { $0.resume() }
        }
    }
    var history: [String] = []
    var queueReply = Envelope.success()
    private var replies: [String: Envelope] = [:]
    func reply(_ command: String, _ envelope: Envelope) { lock.withLock { replies[command] = envelope } }
    private var timeouts: [String: Int] = [:]
    func timeOut(_ head: String, times: Int = 1) { lock.withLock { timeouts[head] = times } }
    var calls: [[String]] { lock.withLock { recorded } }
    var maxConcurrent: Int { lock.withLock { peak } }
    func heads() -> [String] { calls.map { $0.prefix(2).joined(separator: " ") } }
    func run(_ args: [String], host: String?, timeout: TimeInterval?) async -> Envelope {
        let down = lock.withLock { () -> Bool in
            recorded.append(args); running += 1; peak = max(peak, running)
            return serviceDown
        }
        await arrive()
        if delay > 0 {
            await withCheckedContinuation { continuation in
                let timer = DispatchSource.makeTimerSource(flags: .strict, queue: .global(qos: .userInitiated))
                timer.schedule(deadline: .now() + .nanoseconds(Int(delay)))
                timer.setEventHandler { timer.cancel(); continuation.resume() }
                timer.resume()
            }
        }
        defer { lock.withLock { running -= 1 } }
        let head = args.prefix(2).joined(separator: " ")
        if lock.withLock({ () -> Bool in guard let left = timeouts[head], left > 0 else { return false }; timeouts[head] = left - 1; return true }) { return .local("timeout", "The CLI timed out") }
        if let saved = lock.withLock({ replies[head] ?? replies[args.first ?? ""] }) { return saved }
        if head == "framework describe", let describe {
            precondition(host == nil)
            return await describe()
        }
        switch head {
        case "version": return .success(.object(["version": .string(Schema.minCLI), "schema": .string(Schema.id)]))
        case "service ensure":
            lock.withLock { serviceDown = false }
            return .success(.object(["ready": .bool(true)]))
        case "host ls":
            if down { return .local("service_unavailable", "host service transport failed (disconnected)") }
            return .success(.object(["hosts": .array([.object(["id": .string("box-a"), "local": .bool(true)]), .object(["id": .string("box-b"), "permissions": .object(["mode": .string(chosenMode)])])])]))
        case "host set": return partialHostSet ? .local("partial", "Synthetic") : .success()
        case "history ls":
            return .success(.object(["records": .array(history.map { .object(["id": .string($0), "name": .string($0)]) })]))
        case "queue ls": return lock.withLock { queueReply }
        default: return .success()
        }
    }
    func spawnDetached(_ args: [String], host: String?, log: String) -> Envelope { .success() }
}

final class HeldCacheRead: Sendable {
    private let file: String
    private let started = AsyncStream<Void>.makeStream()
    private let resume = DispatchSemaphore(value: 0)

    init(_ file: String) { self.file = file }

    func read(_ url: URL) -> Data? {
        precondition(!Thread.isMainThread, "Startup file reads must be off the main thread")
        let data = try? Data(contentsOf: url)
        if url.lastPathComponent == file {
            started.continuation.yield(())
            started.continuation.finish()
            precondition(resume.wait(timeout: .now() + 10) == .success, "Main actor did not release the cache reader")
        }
        return data
    }

    func wait() async {
        for await _ in started.stream { return }
    }

    func release() { resume.signal() }
}

@main struct AppDataHarness {
    @MainActor static var checks = 0
    @MainActor static func check(_ value: @autoclosure () -> Bool, _ label: String = "", line: Int = #line) { precondition(value(), "AppDataHarness line \(line) " + label); checks += 1 }
    private static func scratch() throws -> URL {
        let dir = URL(fileURLWithPath: ProcessInfo.processInfo.environment["TMPDIR"] ?? NSTemporaryDirectory(), isDirectory: true).appendingPathComponent("airship-data-test-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        return dir
    }

    @MainActor static func testDeadHostNeverStarvesOtherHostsOrKinds() async {
        let gate = ActionGate()
        let dead = GateLane(host: "box-dead", kind: .read)
        for _ in 0..<dead.limit { let entered = await gate.enter(dead); check(entered) }
        let blocked = Task { await gate.enter(dead) }
        try? await Task.sleep(nanoseconds: 20_000_000)
        let start = Date()
        let healthy = await gate.enter(GateLane(host: "box-a", kind: .read))
        let action = await gate.enter(GateLane(host: "box-dead", kind: .action))
        let transfer = await gate.enter(GateLane(host: "box-a", kind: .transfer))
        check(healthy && action && transfer)
        check(Date().timeIntervalSince(start) < 0.5)
        await gate.leave(dead)
        let admitted = await blocked.value
        check(admitted, "A waiting read takes the released slot")
        for _ in 0..<dead.limit { await gate.leave(dead) }
        let again = await gate.enter(dead)
        check(again)
    }

    @MainActor static func testSlowReadTimesOutQuicklyWithoutBlockingAnotherHost() async throws {
        let dir = try scratch(); defer { try? FileManager.default.removeItem(at: dir) }
        let script = dir.appendingPathComponent("airship")
        let started = dir.appendingPathComponent("started")
        try FileManager.default.createDirectory(at: started, withIntermediateDirectories: false)
        try "#!/bin/sh\ncase \"$*\" in *status*box-dead*) : > \(Shell.q(started.path))/$$; exec /bin/sleep 30;; esac\nprintf '%s\\n' '{\"schema\":\"airship/v1\",\"ok\":true,\"data\":{}}'\n".write(to: script, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: script.path)
        let cli = CLI(path: script.path)
        let stuck = (0..<6).map { _ in Task { await cli.run(["status"], host: "box-dead", timeout: 1.5) } }
        let blocked = try await FixtureEvent.waitUntil {
            let children = (try? FileManager.default.contentsOfDirectory(atPath: started.path)) ?? []
            return children.compactMap { Int32($0) }.filter { kill($0, 0) == 0 }.count == 4
        }
        check(blocked, "Four stalled reads must occupy all read slots before measuring host isolation")
        let start = Date()
        let healthy = await cli.run(["status"], host: "box-a")
        let send = await cli.run(["send", "worker", "--text", "hello"], host: "box-dead", timeout: 30)
        check(healthy.succeeded && send.succeeded)
        check(Date().timeIntervalSince(start) < 1.0, "Both commands including launch must finish before the stalled read's 1.5 s timeout")
        for task in stuck { let result = await task.value; check(result.code == "timeout") }
        check(Date().timeIntervalSince(start) < 5, "Queued reads to a dead host drain at the read timeout")
    }

    @MainActor static func testSnapshotCacheRoundTripsPerHostAndMockWritesNothing() throws {
        let dir = try scratch(); defer { try? FileManager.default.removeItem(at: dir) }
        let cache = SnapshotCache(directory: dir.appendingPathComponent("Snapshots"))
        let inventory = [InventoryHost(id: "box-a", local: true), InventoryHost(id: "box/b")]
        cache.save(inventory: inventory)
        cache.save(host: "box-a", status: HostStatus(id: "box-a", units: [Unit(name: "old")]))
        cache.save(host: "box-a", status: HostStatus(id: "box-a", units: [Unit(name: "worker")]), at: Date(timeIntervalSince1970: 100))
        cache.save(host: "box/b", status: HostStatus(id: "box/b", label: "Second"))
        cache.save(host: "gone", status: HostStatus(id: "gone"))
        check(SnapshotCache(directory: dir.appendingPathComponent("Snapshots")).load().inventory.isEmpty, "Writes are debounced off the caller")
        cache.flush()
        let loaded = SnapshotCache(directory: dir.appendingPathComponent("Snapshots")).load()
        check(loaded.inventory == inventory)
        check(loaded.hosts["box-a"]?.status.units?.first?.name == "worker")
        check(loaded.hosts["box-a"]?.saved == 100)
        check(loaded.hosts["box/b"]?.status.label == "Second")
        check(loaded.hosts["gone"] == nil, "Hosts outside the inventory are not restored")
        cache.save(host: "box/b", status: HostStatus(id: "box-a")); cache.flush()
        check(cache.load().hosts["box/b"] == nil, "A file for a different machine cannot supply this host's rows")
        cache.save(host: "box/b", status: HostStatus(id: "box/b")); cache.flush()
        cache.remove(host: "box/b"); cache.flush()
        check(SnapshotCache(directory: dir.appendingPathComponent("Snapshots")).load().hosts["box/b"] == nil)
        let settled = cache.writes
        var frame = HostStatus(id: "box-a", label: "Box A", stale_s: 1, ts: 10, metrics: HostMetrics(load1: 0.5), units: [Unit(name: "worker")])
        cache.save(host: "box-a", status: frame, at: Date(timeIntervalSince1970: 200)); cache.flush()
        check(cache.writes == settled + 1 && SnapshotCache(directory: dir.appendingPathComponent("Snapshots")).load().hosts["box-a"]?.saved == 200)
        for tick in 1...50 {
            frame.ts = 10 + Double(tick) * 5; frame.stale_s = Double(tick % 3); frame.metrics = HostMetrics(load1: Double(tick))
            cache.save(host: "box-a", status: frame, at: Date(timeIntervalSince1970: 200 + Double(tick) * 5))
        }
        cache.flush()
        check(cache.writes == settled + 1, "Frames that differ only in time and load are not rewritten")
        frame.units = [Unit(name: "worker"), Unit(name: "second")]
        for _ in 0..<5 { cache.save(host: "box-a", status: frame, at: Date(timeIntervalSince1970: 460)) }
        cache.flush()
        check(cache.writes == settled + 2 && SnapshotCache(directory: dir.appendingPathComponent("Snapshots")).load().hosts["box-a"]?.status.units?.count == 2, "A changed frame is written once")
        cache.save(host: "box-a", status: frame, at: Date(timeIntervalSince1970: 460 + SnapshotCache.refresh)); cache.flush()
        check(cache.writes == settled + 3, "An unchanged frame refreshes its saved time only occasionally")
        let silent = SnapshotCache(directory: nil)
        silent.save(inventory: inventory); silent.flush()
        check(silent.load().inventory.isEmpty)
    }

    @MainActor static func testStoreShowsCachedSnapshotAsStaleThenLiveData() async throws {
        let dir = try scratch(); defer { try? FileManager.default.removeItem(at: dir) }
        let runner = DataRunner()
        let first = AirshipStore(env: [:], runner: runner, snapshotDirectory: dir)
        check(first.frames.isEmpty)
        await first.launch()
        first.apply(.host(id: "box-a", status: HostStatus(id: "box-a", reachable: true, units: [Unit(name: "worker")]), ts: 1))
        let remote = HostStatus(id: "box-b", reachable: true, units: [Unit(name: "remote")],
                                decisions: [Decision(id: "d-remote", status: "open")], history: [])
        first.apply(.host(id: "box-b", status: remote, ts: 1))
        first.apply(.hostError(id: "box-b", error: BriefError(code: "unreachable", message: "offline"), ts: 2))
        first.shutdown()
        let second = AirshipStore(env: [:], runner: runner, feedsEnabled: true, snapshotDirectory: dir)
        await second.settleRestoration()
        check(second.hosts == ["box-a", "box-b"])
        check(second.units.map(\.1.name) == ["worker", "remote"])
        check(second.localHost == "box-a")
        check(second.frames["box-b"]?.error == nil, "Only the last good frame is cached")
        check(second.isStale("box-a") && !second.canMutate("box-a"), "Cached rows are shown but never trusted for actions")
        second.apply(.host(id: "box-a", status: HostStatus(id: "box-a", reachable: true, units: [Unit(name: "fresh")]), ts: 5))
        check(second.units.map(\.1.name) == ["fresh", "remote"])
        check(!second.isStale("box-a") && second.canMutate("local"))
        check(second.isStale("box-b") && second.isStale("box-b", now: Date()) && !second.canMutate("box-b"),
              "A recent snapshot stays read-only when a different host connects")
        let target = TermTarget(host: "box-b", target: "remote", title: "remote")
        let answer = QueuedAnswer(id: "d-remote", host: "box-b", text: "keep this", accept: false)
        second.answers.put(answer)
        second.apply(.beat(id: "box-b", ts: 6))
        await second.reloadInventory()
        await second.retryAnswers()
        check(!second.canSend(target) && second.answers.items == [answer] && !runner.calls.contains(answer.argv),
              "Inventory and heartbeats cannot release an answer to a cached decision")
        let write = ["restart", "remote"]
        let refused = await second.action(write, host: "box-b")
        let inline = await second.cli.run(["start", "--host=box-b", "--prompt", "--dry-run"], host: "box-a")
        let detached = second.detach(["adopt", "remote"], host: "box-b")
        check(!inline.succeeded && !detached.succeeded && !runner.calls.contains { $0.first == "start" },
              "The explicit destination controls admission even when input looks like an option")
        let read = await second.action(["doctor"], host: "box-b")
        check(!refused.succeeded && !runner.calls.contains(write) && read.succeeded, "Stale rows allow diagnostics only")
        second.apply(.host(id: "box-b", status: remote, ts: 7))
        await second.retryAnswers()
        let sent = await second.action(write, host: "box-b")
        check(second.canSend(target) && sent.succeeded && runner.calls.filter { $0 == write }.count == 1,
              "An identical live snapshot enables actions without replaying a refused command")
        check(second.answers.items.isEmpty && runner.calls.filter { $0 == answer.argv }.count == 1)
        second.shutdown()
        let mock = AirshipStore(env: ["AIRSHIP_MOCK": "1"], snapshotDirectory: dir.appendingPathComponent("mock"))
        mock.apply(.host(id: "studio", status: HostStatus(id: "studio", reachable: true), ts: 1))
        mock.shutdown()
        check(!FileManager.default.fileExists(atPath: dir.appendingPathComponent("mock").path), "Mock mode writes no durable state")
    }

    @MainActor static func testStartupWhileCacheReadIsHeld() async throws {
        let dir = try scratch(); defer { try? FileManager.default.removeItem(at: dir) }
        let cache = SnapshotCache(directory: dir)
        let ids = ["box-b", "gone", "box-a", "moved", "silent", "error", "box-c"]
        cache.save(inventory: ids.map { InventoryHost(id: $0, local: $0 == "box-a") })
        for id in ids {
            cache.save(host: id, status: HostStatus(id: id, reachable: true, units: [Unit(name: "old-" + id)]))
        }
        cache.flush()
        let gate = HeldCacheRead(SnapshotCache.fileName("box-c"))
        let runner = DataRunner()
        let order = ["box-a", "box-c", "box-b", "moved", "silent", "error", "new"]
        runner.reply("host ls", .success(.object(["hosts": .array(order.map { id in
            .object(["id": .string(id), "local": .bool(id == "box-a"), "label": .string("live-" + id),
                     "ssh": id == "moved" ? .string("another-box") : .null])
        })])))
        let store = AirshipStore(env: [:], runner: runner, snapshotDirectory: dir, cacheReader: { gate.read($0) })
        defer { store.shutdown() }
        await gate.wait()
        check(store.hosts.isEmpty && store.units.isEmpty, "The window can use the store while the last file is outstanding")
        await store.launch()
        check(store.hosts == order && store.cliVersion == Schema.minCLI, "Supporting reads complete independently of disk")
        store.apply(.host(id: "box-a", status: HostStatus(id: "box-a", units: [Unit(name: "live")]), ts: nil))
        store.apply(.hostError(id: "error", error: BriefError(code: "unreachable", message: "offline"), ts: nil))
        store.apply(.beat(id: "silent", ts: nil))
        check(store.units.map(\.1.name) == ["live"])
        gate.release()
        await store.settleRestoration()
        check(store.hosts == order && store.inventory.first?.label == "live-box-a" && store.localHost == "box-a")
        check(store.units.map(\.1.name) == ["live", "old-box-c", "old-box-b"], "Only untouched hosts join the live rows, in current inventory order")
        check(store.frames["error"]?.error?.code == "unreachable" && store.frames["silent"] == nil)
        check(store.frames["gone"] == nil && store.frames["moved"] == nil && store.frames["new"] == nil)
        check(store.isStale("box-b", now: Date()) && !store.canMutate("box-b") && !store.isStale("box-a"))
        runner.reply("host ls", .success(.object(["hosts": .array([
            .object(["id": .string("box-a"), "local": .bool(true)]),
            .object(["id": .string("box-b"), "ssh": .string("another-box")])
        ])])))
        await store.reloadInventory()
        check(store.units.map(\.1.name) == ["live"] && store.frames["box-b"] == nil && store.frames["box-c"] == nil,
              "A removed machine and a reassigned name lose their cached rows")
    }

    @MainActor static func testObsoleteStartupReads() async throws {
        let dir = try scratch(); defer { try? FileManager.default.removeItem(at: dir) }
        let cache = SnapshotCache(directory: dir)
        for transition in ["empty", "readded", "relaunch", "disconnect", "restart", "resync", "runner", "shutdown"] {
            cache.save(inventory: [InventoryHost(id: "box-b")])
            cache.save(host: "box-b", status: HostStatus(id: "box-b", units: [Unit(name: "old")]))
            cache.flush()
            let gate = HeldCacheRead(SnapshotCache.fileName("box-b"))
            let runner = DataRunner()
            let store = AirshipStore(env: [:], runner: runner, snapshotDirectory: dir, cacheReader: { gate.read($0) })
            await gate.wait()
            let pending = store.startup.restoration
            switch transition {
            case "empty", "readded":
                runner.reply("host ls", .success(.object(["hosts": .array([])])))
                await store.reloadInventory()
                if transition == "readded" {
                    runner.reply("host ls", .success(.object(["hosts": .array([.object(["id": .string("box-b")])])])))
                    await store.reloadInventory()
                }
            case "relaunch": await store.launch(); await store.launch()
            case "disconnect": store.feedState(true); store.feedState(false); store.feedState(true)
            case "restart": store.feedLaunched(interval: 5); store.feedLaunched(interval: 5)
            case "resync": store.apply(.resync)
            case "runner": store.cli = DataRunner()
            default: store.shutdown()
            }
            gate.release()
            await pending?.value
            check(store.frames.isEmpty && store.units.isEmpty, "Obsolete cache result after " + transition)
            if transition == "empty" { check(store.hosts.isEmpty) }
            if transition != "shutdown" { store.shutdown() }
        }
        let mock = AirshipStore(env: ["AIRSHIP_MOCK": "1"], runner: DataRunner(), snapshotDirectory: dir,
                                cacheReader: { _ in preconditionFailure("Mock mode read the cache") })
        await mock.settleRestoration()
        check(mock.hosts.isEmpty)
        mock.shutdown()
    }

    @MainActor static func testLaunchReadsRunInParallelWithoutPrechecks() async {
        let runner = DataRunner(); runner.holdUntil(4)
        let store = AirshipStore(env: [:], runner: runner)
        let launch = Task { await store.launch() }
        let deadline = Date().addingTimeInterval(30)
        while runner.maxConcurrent < 4, Date() < deadline { try? await Task.sleep(for: .milliseconds(5)) }
        check(runner.maxConcurrent == 4, "All four launch reads are in flight together")
        await launch.value
        check(Set(runner.heads()) == ["version", "doctor", "host ls", "framework describe"])
        check(runner.calls.count == 4)
        check(store.inventory.compactMap(\.id) == ["box-a", "box-b"]); check(store.cliVersion == Schema.minCLI)
        store.shutdown()
    }

    @MainActor static func testFrameworkChangesDuringLaunch() async {
        let runner = DataRunner()
        var held: [CheckedContinuation<Envelope, Never>] = []
        runner.describe = { await withCheckedContinuation { held.append($0) } }
        let store = AirshipStore(env: [:], runner: runner)
        defer { store.shutdown() }
        func frame(_ host: String, _ identity: String, _ time: Double) {
            let status = HostStatus(id: host, reachable: true, framework: FrameworkStatus(identity: identity))
            store.apply(.host(id: host, status: status, ts: time))
        }
        func waitFor(_ ready: () -> Bool) async {
            for _ in 0..<1000 {
                if ready() { return }
                await Task.yield()
            }
            check(ready(), "Framework read did not settle")
        }
        func complete(_ identity: String) {
            check(held.count == 1, "Only one local framework read may occupy a slot")
            held.removeFirst().resume(returning: .success(.object(["identity": .string(identity)])))
        }
        func describes() -> Int { runner.heads().filter { $0 == "framework describe" }.count }

        let launch = Task { await store.launch() }
        await waitFor { !held.isEmpty }
        frame("box-a", "base", 1)
        frame("box-b", "remote", 1)
        complete("base")
        await launch.value
        check(describes() == 1 && store.framework.identity == "base", "Launch covers both initial frames")

        store.feedState(false)
        frame("box-b", "remote", 2)
        frame("box-a", "next", 2)
        await waitFor { !held.isEmpty }
        frame("box-a", "latest", 3)
        frame("box-b", "other", 3)
        frame("box-a", "obsolete", 1)
        complete("next")
        await waitFor { !held.isEmpty }
        check(store.framework.identity == "base", "Superseded reads never replace the displayed framework")
        complete("latest")
        await waitFor { store.framework.identity == "latest" }
        check(describes() == 3, "Changes during a read share one follow-up")

        let refresh = Task { await store.reloadFramework() }
        await waitFor { !held.isEmpty }
        let old = held.removeFirst()
        let relaunch = Task { await store.launch() }
        await waitFor { !held.isEmpty }
        complete("reconnected")
        await relaunch.value
        old.resume(returning: .success(.object(["identity": .string("old")])))
        _ = await refresh.value
        check(store.framework.identity == "reconnected", "A previous launch cannot overwrite a fresh result")
    }

    @MainActor static func testUnavailableServiceIsEnsuredOnceThenReadsRepeat() async {
        let runner = DataRunner(); runner.serviceDown = true
        let store = AirshipStore(env: [:], runner: runner)
        await store.launch()
        let heads = runner.heads()
        check(!(heads.contains("service status")))
        check(heads.filter { $0 == "service ensure" }.count == 1)
        check(heads.filter { $0 == "host ls" }.count == 2)
        check(store.connectionFailure == nil); check(store.inventory.count == 2)
        store.shutdown()
    }

    @MainActor static func testAnsweredStatusErrorIsNotReportingRatherThanOffline() throws {
        let store = AirshipStore(env: [:], runner: DataRunner(), feedsEnabled: true)
        defer { store.shutdown() }
        store.feedState(true)
        store.apply(.host(id: "box-a", status: HostStatus(id: "box-a", reachable: true, units: [Unit(name: "worker")]), ts: 1))
        check(HostTrouble.of("box-a", store) == nil && HostReport.of("box-a", store) == .reporting)
        check(HostReport.of("box-c", store).label == "not reporting")
        let message = "status host frame exceeds 256 KiB"
        for (index, reachable) in [Bool?.some(true), nil, false].enumerated() {
            store.apply(.hostError(id: "box-a", error: BriefError(code: "store_busy", message: message, reachable: reachable), ts: Double(index + 2)))
            check(HostTrouble.of("box-a", store) == HostTrouble(title: "Not reporting", message: message), "A size error is not an offline host")
            check(HostReport.of("box-a", store).label == "not reporting", "Settings and the sidebar agree")
            check(store.frames["box-a"]?.units?.first?.name == "worker" && !store.canMutate("box-a"))
        }
        store.apply(.hostError(id: "box-a", error: BriefError(code: "internal", message: "Collection failed", reachable: true), ts: 5))
        check(HostTrouble.of("box-a", store)?.title == "Not reporting")
        store.apply(.hostError(id: "box-a", error: BriefError(code: "unreachable", message: "No route", reachable: false), ts: 6))
        check(HostTrouble.of("box-a", store) == HostTrouble(title: "Offline", message: "No route"))
        check(HostReport.of("box-a", store).label == "offline")
        let status = try JSONDecoder().decode(HostStatus.self, from: Data(#"{"id":"box-a","reachable":true,"units":[],"stopped_omitted":12,"stopped":[{"owner":"u-planner","role":"lane","count":12}]}"#.utf8))
        store.apply(.host(id: "box-a", status: status, ts: 7))
        check(HostTrouble.of("box-a", store) == nil, "A trimmed frame is a healthy report")
    }

    @MainActor static func testOmittedQueueIsReadInsteadOfTreatedAsEmpty() async throws {
        let runner = DataRunner()
        let store = AirshipStore(env: [:], runner: runner)
        defer { store.shutdown() }
        func reply(_ status: String, revision: Int) throws {
            let queue = MessageQueue(unit: "worker", revision: revision, messages: [QueuedMessage(id: "note", text: "Next step", status: status)])
            runner.queueReply = .success(try JSONDecoder().decode(JSONValue.self, from: JSONEncoder().encode(queue)))
        }
        func reads() -> Int { runner.calls.filter { $0 == ["queue", "ls", "u-worker"] }.count }
        func settle(_ done: () -> Bool) async throws {
            for _ in 0..<400 { if done() { return }; try await Task.sleep(for: .milliseconds(5)) }
        }
        var unit = try JSONDecoder().decode(Unit.self, from: Data(#"{"name":"worker","unit_id":"u-worker","activity":"idle","fields_omitted":["last_message","queue"],"queue_revision":3}"#.utf8))
        check(unit.queueOmitted && !Unit(name: "worker").queueOmitted)
        let target = TermTarget(host: "box-a", target: "worker", title: "worker")
        runner.queueReply = .local("timeout", "The CLI timed out")
        store.apply(.host(id: "box-a", status: HostStatus(id: "box-a", reachable: true, units: [unit]), ts: 1))
        store.openTerminal("box-a", "worker")
        store.chat.draft = "Hello"
        try await settle { store.chat.queueFailure != nil }
        check(store.chat.queueFailure?.code == "timeout" && !store.chat.canSubmit(target, store: store), "The composer waits for an omitted queue")
        try reply("pending", revision: 3)
        await store.chat.inspectQueue(target, store: store)
        check(store.chat.canSubmit(target, store: store), "A read queue admits the composer")
        store.chat.draft = ""
        check(store.chat.queue(unit).messages?.map(\.id) == ["note"], "Opening a thread reads its omitted queue")
        try reply("delivering", revision: 4)
        unit.queue_revision = 4
        store.apply(.host(id: "box-a", status: HostStatus(id: "box-a", reachable: true, units: [unit]), ts: 2))
        try await settle { store.chat.queue(unit).revision == 4 }
        check(store.chat.queue(unit).messages?.first?.status == "delivering", "A later frame reads it again")

        check(store.chat.beginMessage(TermTarget(host: "box-a", target: "worker", title: "worker"), text: "Hello", unit: unit, store: store) == nil, "An unread queue never admits a message")
        let message = UnitMessageDraft(host: "box-a", unit: unit)
        message.text = "Hello"
        let before = reads()
        await message.send(store: store)
        check(reads() > before && message.failure?.code == "not_ready" && message.text == "Hello", "A message being delivered blocks the send")
        runner.queueReply = .local("timeout", "The CLI timed out")
        await message.send(store: store)
        check(message.failure?.code == "timeout" && message.text == "Hello" && !message.busy, "An unreadable queue keeps the draft")
        check(!runner.calls.contains { $0.first == "send" })
        try reply("pending", revision: 5)
        await message.send(store: store)
        check(runner.calls.filter { $0.first == "send" }.count == 1 && message.text.isEmpty)
    }

    @MainActor static func testOmittedQueueFollowsItsRevisionAndRetries() async throws {
        let runner = DataRunner()
        let store = AirshipStore(env: [:], runner: runner)
        defer { store.shutdown() }
        store.chat.omittedQueue.firstRetry = .milliseconds(20)
        let target = TermTarget(host: "box-a", target: "worker", title: "worker")
        func queue(_ status: String, _ revision: Int) -> MessageQueue {
            MessageQueue(unit: "worker", revision: revision, messages: [QueuedMessage(id: "note", text: "Next step", status: status)])
        }
        func reply(_ status: String, _ revision: Int) throws {
            runner.queueReply = .success(try JSONDecoder().decode(JSONValue.self, from: JSONEncoder().encode(queue(status, revision))))
        }
        func omitted(_ revision: Int) -> Unit {
            var unit = Unit(name: "worker")
            unit.unit_id = "u-worker"; unit.activity = "idle"; unit.fields_omitted = ["last_message", "queue"]; unit.queue_revision = revision
            return unit
        }
        func frame(_ unit: Unit, _ ts: Double) { store.apply(.host(id: "box-a", status: HostStatus(id: "box-a", reachable: true, units: [unit]), ts: ts)) }
        func reads() -> Int { runner.calls.filter { $0 == ["queue", "ls", "u-worker"] }.count }
        func settle(_ done: () -> Bool) async throws {
            for _ in 0..<400 { if done() { return }; try await Task.sleep(for: .milliseconds(5)) }
        }
        var visible = Unit(name: "worker")
        visible.unit_id = "u-worker"; visible.activity = "idle"; visible.queue = queue("pending", 3)
        frame(visible, 1)
        store.openTerminal("box-a", "worker")
        store.chat.selectDraft(target, store: store)
        store.chat.draft = "Hello"
        check(store.chat.canSubmit(target, store: store) && reads() == 0)

        frame(omitted(3), 2)
        try await Task.sleep(for: .milliseconds(60))
        check(reads() == 0 && store.chat.canSubmit(target, store: store), "A queue already held at the omitted revision is not read again")

        runner.queueReply = .local("timeout", "The CLI timed out")
        frame(omitted(4), 3)
        check(!store.chat.canSubmit(target, store: store), "An older snapshot does not count as a read queue")
        try await settle { store.chat.queueFailure != nil }
        check(store.chat.queueFailure?.code == "timeout" && !store.chat.canSubmit(target, store: store))
        try reply("delivering", 4)
        store.apply(.beat(id: "box-a", ts: 4))
        try await settle { store.chat.queue(nil).revision == 4 }
        check(store.chat.queueFailure == nil && store.chat.queue(nil).messages?.first?.status == "delivering", "A failed read recovers with only beats arriving")
        check(!store.chat.canSubmit(target, store: store), "A message being delivered blocks the composer")

        let settled = reads()
        var renamed = omitted(4)
        renamed.activity = "working"
        frame(renamed, 5)
        frame(omitted(4), 6)
        try await Task.sleep(for: .milliseconds(60))
        check(reads() == settled, "Frames that leave the queue alone do not read it")

        try reply("delivered", 5)
        frame(omitted(5), 7)
        try await settle { store.chat.queue(nil).revision == 5 }
        check(reads() == settled + 1 && store.chat.canSubmit(target, store: store), "Delivery alone releases the composer")

        func row(_ messages: [QueuedMessage], _ revision: Int) -> Unit {
            var unit = Unit(name: "worker")
            unit.unit_id = "u-worker"; unit.activity = "idle"; unit.queue = MessageQueue(unit: "worker", revision: revision, messages: messages)
            return unit
        }
        for (outcome, base) in [("queued", 6), ("sent", 10)] {
            var sent = ConversationInput(text: "Own message", command: ["send", "u-worker"], unitID: "u-worker")
            sent.complete(.success(.object(["result": .string(outcome), "message_id": .string("own-\(base)"), "operation_id": .string("own-send-\(base)"), "revision": .number(Double(base))])))
            store.chat.inputs.append(sent)
            var own = QueuedMessage(id: "own-\(base)", text: "Own message", status: "delivering", operation: "own-send-\(base)")
            let before = reads()
            if outcome == "queued" {
                frame(row([own], base + 1), Double(base + 2))
                try await Task.sleep(for: .milliseconds(60))
                check(reads() == before && store.chat.inputs.last?.phase == .attempted, "A row that lists the message needs no read")
            }
            own.status = "delivered"; own.native_event_id = "native-own-\(base)"
            runner.queueReply = .local("timeout", "The CLI timed out")
            frame(row([], base + 2), Double(base + 3))
            try await settle { store.chat.queueFailure != nil }
            check(store.chat.inputs.last?.id == sent.id && store.chat.inputs.last?.phase == (outcome == "sent" ? .delivered : .attempted) && store.chat.inputs.last?.nativeEventID == nil, "A message that left its row stays until its outcome is read")
            runner.queueReply = .success(try JSONDecoder().decode(JSONValue.self, from: JSONEncoder().encode(MessageQueue(unit: "worker", revision: base + 2, messages: [own]))))
            try await settle { store.chat.inputs.last?.nativeEventID == "native-own-\(base)" }
            check(store.chat.inputs.last?.nativeEventID == "native-own-\(base)" && store.chat.canSubmit(target, store: store), "The full queue supplies the receipt a row leaves out")
            let known = reads()
            frame(row([], base + 3), Double(base + 4))
            try await Task.sleep(for: .milliseconds(60))
            check(reads() == known && store.chat.inputs.last?.phase == .delivered, "A known delivery is not read again")
        }
    }

    @MainActor static func testHostShowsAppliedModeUntilTheChosenOneArrives() {
        let store = AirshipStore(env: [:], runner: DataRunner(), feedsEnabled: true)
        defer { store.shutdown() }
        store.inventory = [InventoryHost(id: "box-b", permissions: HostPermissions(mode: "unattended"))]
        check(store.permissions("box-b")?.mode == "unattended", "The chosen mode shows before the first report")
        store.apply(.host(id: "box-b", status: HostStatus(id: "box-b", reachable: true, permissions: HostPermissions(mode: "ask"), units: []), ts: 1))
        check(store.permissions("box-b")?.mode == "ask" && store.permissions("box-b")?.policy_stale == true, "A host that has not applied the change shows what it runs with")
        store.apply(.host(id: "box-b", status: HostStatus(id: "box-b", reachable: true, permissions: HostPermissions(mode: "unattended"), units: []), ts: 2))
        check(store.permissions("box-b")?.mode == "unattended" && store.permissions("box-b")?.policy_stale == false, "The pending mark clears once the host applies it")
    }

    @MainActor static func testChosenModeIsReadAgainWhileFramesStayTheSame() async {
        let runner = DataRunner()
        let store = AirshipStore(env: [:], runner: runner, feedsEnabled: true)
        defer { store.shutdown() }
        func reads() -> Int { runner.heads().filter { $0 == "host ls" }.count }
        func settle(_ mode: String) async {
            for _ in 0..<200 where store.inventory.last?.permissions?.mode != mode { try? await Task.sleep(nanoseconds: 5_000_000) }
        }
        func report(_ ts: Double) { store.apply(.host(id: "box-b", status: HostStatus(id: "box-b", reachable: true, permissions: HostPermissions(mode: "ask"), units: []), ts: ts)) }
        await store.reloadInventory()
        report(1)
        check(store.permissionNote("box-b") == nil && reads() == 1, "A matching mode needs no read inside the interval")
        runner.chosenMode = "unattended"
        store.inventoryWatch.readAt = .distantPast
        store.apply(.beat(id: "box-b", ts: 2))
        await settle("unattended")
        check(store.permissions("box-b")?.mode == "ask" && store.permissionNote("box-b") == "Full Access is chosen but box-b hasn't applied it yet", "A mode chosen elsewhere is marked pending and named")
        report(3)
        for _ in 0..<200 where reads() < 3 { try? await Task.sleep(nanoseconds: 5_000_000) }
        runner.chosenMode = "ask"
        runner.timeOut("host ls")
        store.inventoryWatch.readAt = .distantPast
        report(4)
        for _ in 0..<200 where reads() < 4 { try? await Task.sleep(nanoseconds: 5_000_000) }
        report(5)
        check(reads() == 4 && store.permissions("box-b")?.policy_stale == true, "A failed read waits for the interval and keeps the mark")
        store.inventoryWatch.readAt = .distantPast
        report(6)
        await settle("ask")
        check(store.permissions("box-b")?.policy_stale == false && store.permissionNote("box-b") == nil, "Reverting the choice clears the mark without a new report")
    }

    @MainActor static func testPartialHostChangeReadsTheInventory() async {
        let runner = DataRunner()
        let store = AirshipStore(env: [:], runner: runner, feedsEnabled: true)
        defer { store.shutdown() }
        runner.partialHostSet = true
        await store.action(["host", "set", "box-b", "--permissions", "ask"])
        check(runner.heads().contains("host ls"), "A partly applied host change reads the saved choice")
    }

    @MainActor static func testOnlyRetryableServiceFailuresRepeatReads() {
        func failure(_ details: JSONValue?) -> Envelope {
            var result = Envelope.local("service_unavailable", "Synthetic")
            result.error?.details = details
            return result
        }
        check(CLIArgs.transientFailure(failure(nil)) && CLIArgs.transientFailure(failure(.object(["retryable": .bool(true)]))), "A read repeats while the service comes back")
        check(!CLIArgs.transientFailure(failure(.object(["retryable": .bool(false)]))), "A refused identity is not retried")
        check(!CLIArgs.transientFailure(.local("invalid_value", "Synthetic")))
    }

    @MainActor static func testUnreachableHostKeepsLastRowsAndRecovers() {
        let store = AirshipStore(env: [:], runner: DataRunner(), feedsEnabled: true)
        defer { store.shutdown() }
        store.apply(.host(id: "box-a", status: HostStatus(id: "box-a", reachable: true, units: [Unit(name: "local")]), ts: 1))
        store.apply(.host(id: "box-b", status: HostStatus(id: "box-b", label: "Second", reachable: true, units: [Unit(name: "remote")]), ts: 1))
        store.apply(.host(id: "box-b", status: HostStatus(id: "box-b", reachable: false, error: BriefError(code: "unreachable", message: "No route")), ts: 2))
        check(store.frames["box-b"]?.units?.first?.name == "remote", "An unreachable entry never empties the list")
        check(store.frames["box-b"]?.label == "Second")
        check(store.frames["box-b"]?.reachable == false); check(store.frames["box-b"]?.error?.message == "No route")
        check(store.isStale("box-b")); check(!(store.canMutate("box-b")))
        check(!(store.isStale("box-a"))); check(store.canMutate("box-a"), "One dead host leaves the others usable")
        check(store.units.map(\.1.name) == ["local", "remote"])
        store.apply(.host(id: "box-b", status: HostStatus(id: "box-b", label: "Second", reachable: true, units: [Unit(name: "remote"), Unit(name: "new")]), ts: 3))
        check(store.frames["box-b"]?.error == nil); check(!(store.isStale("box-b"))); check(store.canMutate("box-b"))
        check(store.units.count == 3)
        store.feedState(false)
        check(store.units.count == 3, "A feed outage keeps every row")
        check(!(store.canMutate("box-a")))
        store.feedState(true)
        store.apply(.beat(id: "box-a", ts: 4))
        check(store.connection == .connected && !store.canMutate("box-a") && !store.canMutate("box-b"),
              "A transport connection and a heartbeat cannot confirm the previous generation")
        let local = HostStatus(id: "box-a", reachable: true, units: [Unit(name: "local")])
        let remote = HostStatus(id: "box-b", reachable: true, units: [Unit(name: "remote"), Unit(name: "new")])
        store.apply(.host(id: "box-a", status: local, ts: 1))
        store.apply(.beat(id: "box-b", ts: 2))
        check(store.canMutate("box-a") && store.isStale("box-b") && !store.canMutate("box-b") && store.units.count == 3)
        store.apply(.hostError(id: "box-b", error: BriefError(code: "store_busy", reachable: true), ts: 3))
        store.apply(.host(id: "box-b", status: remote, ts: 2))
        store.apply(.beat(id: "box-b", ts: 4))
        check(!store.canMutate("box-b"), "An older report and a heartbeat cannot override an error")
        store.apply(.host(id: "box-b", status: remote, ts: 5))
        check(store.canMutate("box-b"))
        store.feedLaunched(interval: 5)
        store.apply(.host(id: "box-a", status: local, ts: 0))
        check(store.connection == .connected && store.canMutate("box-a") && !store.canMutate("box-b"),
              "A same-interval relaunch invalidates reports without a visible disconnect")
        store.apply(.host(id: "box-b", status: HostStatus(id: "box-b", reachable: true), ts: 0))
        check(!store.canMutate("box-b") && store.units.count == 3, "Incomplete reports preserve the previous rows")
        store.apply(.host(id: "box-b", status: remote, ts: 1))
        check(store.canMutate("box-b"), "Ordering restarts with each feed")
        store.apply(.resync)
        store.apply(.beat(id: "box-b", ts: 1))
        check(store.isStale("box-b") && !store.canMutate("box-b") && store.units.count == 3)
        store.apply(.host(id: "box-b", status: remote, ts: nil))
        check(store.canMutate("box-b") && !store.canMutate("box-a"))
    }

    @MainActor static func testBatchHealthAndCompletionDeadlines() {
        let store = AirshipStore(env: ["AIRSHIP_MOCK": "1"], runner: DataRunner())
        defer { store.shutdown() }
        let delivery = FeedDelivery(), now = Date()
        var batches = 0, trees = 0, posts: [NotificationPost] = []
        store.notifier.onPost = { posts.append($0) }
        store.completions.tree = { host, store in
            trees += 1
            return SidebarTree.tree(host, store)
        }
        func batch(_ lines: [FeedLine], at seconds: Double) {
            for line in lines { _ = delivery.enqueue(.line(line), session: delivery.capture()) }
            delivery.drain(onLine: store.applyFeedLine, onState: store.feedState, onInterval: { _ in }) {
                batches += 1
                store.finishFeedBatch(now: now.addingTimeInterval(seconds))
            }
        }
        let planner = Unit(name: "planner", role: "orchestrator", activity: "idle", unit_id: "u-planner")
        var lane = Unit(name: "build", role: "lane", activity: "working", owner: "box-a:u-planner")
        func frame(_ host: String, _ unit: Unit) -> FeedLine {
            .host(id: host, status: HostStatus(id: host, reachable: true, units: [unit]), ts: nil)
        }
        batch([frame("box-a", planner), frame("box-b", lane)], at: 0)
        check(batches == 1 && trees == 2, "The batch sees both hosts before checking lane ownership")
        let beats = [FeedLine.beat(id: "box-a", ts: nil), .beat(id: "box-b", ts: nil)]
        store.lastSeen = ["box-a": .distantPast, "box-b": .distantPast]
        check(store.isStale("box-a") && store.isStale("box-b"))
        for _ in 0..<20 { batch(beats, at: 1) }
        check(!store.isStale("box-a") && !store.isStale("box-b"), "Both hosts recover by the end of the beat batch")
        check(batches == 21 && trees == 2, "Forty unchanged beats build no more session trees")
        lane.owner = "operator"
        batch([frame("box-b", lane)], at: 2)
        let afterChange = trees
        store.inventory = [InventoryHost(id: "box-a", label: "Renamed"), InventoryHost(id: "box-b")]
        store.frames["box-b"]?.metrics = HostMetrics(load1: 3)
        store.updateHealth(now: now.addingTimeInterval(30))
        check(store.isStale("box-a") && store.isStale("box-b"), "A silent host still goes stale")
        store.updateHealth(now: now.addingTimeInterval(60))
        store.updateHealth(now: now.addingTimeInterval(62))
        check(posts.isEmpty, "Completion still waits for the notification burst window")
        store.updateHealth(now: now.addingTimeInterval(92))
        check(posts.count == 1 && posts.first?.kind == .finished && posts.first?.unit == "planner")
        check(posts.first?.machine == "Renamed" && trees == afterChange, "Cached summaries use fresh labels through the deadline")
    }

    @MainActor static func testOneHostUpdateDoesNotInvalidateOtherHostsOrUnitList() {
        let store = AirshipStore(env: [:], runner: DataRunner())
        defer { store.shutdown() }
        store.apply(.host(id: "box-a", status: HostStatus(id: "box-a", reachable: true, metrics: HostMetrics(load1: 1), units: [Unit(name: "a")]), ts: 1))
        store.apply(.host(id: "box-b", status: HostStatus(id: "box-b", reachable: true, units: [Unit(name: "b")]), ts: 1))
        var otherHost = 0, sameHost = 0, unitList = 0, hostList = 0, otherUnit = 0, sameUnit = 0
        withObservationTracking { _ = store.unit("box-b", "b") } onChange: { otherUnit += 1 }
        withObservationTracking { _ = store.unitForDisplay(TermTarget(host: "box-a", target: "a", title: "a")) } onChange: { sameUnit += 1 }
        func track() {
            withObservationTracking { _ = store.frames["box-b"] } onChange: { otherHost += 1 }
            withObservationTracking { _ = store.frames["box-a"] } onChange: { sameHost += 1 }
            withObservationTracking { _ = store.units } onChange: { unitList += 1 }
            withObservationTracking { _ = store.hosts } onChange: { hostList += 1 }
        }
        track()
        store.apply(.host(id: "box-a", status: HostStatus(id: "box-a", reachable: true, metrics: HostMetrics(load1: 2), units: [Unit(name: "a")]), ts: 2))
        check([otherHost, sameHost, unitList, hostList].elementsEqual([0, 1, 0, 0]))
        track()
        store.apply(.host(id: "box-a", status: HostStatus(id: "box-a", reachable: true, metrics: HostMetrics(load1: 2), units: [Unit(name: "a")]), ts: 3))
        check([otherHost, sameHost, unitList, hostList].elementsEqual([0, 1, 0, 0]), "An identical frame invalidates nothing")
        store.apply(.host(id: "box-a", status: HostStatus(id: "box-a", reachable: true, units: [Unit(name: "a"), Unit(name: "c")]), ts: 4))
        check(otherHost == 0 && sameHost == 2 && unitList > 0 && hostList == 0, "A changed unit list reaches its observers")
        check(otherUnit == 1 && sameUnit == 1, "Only a membership change reaches a single unit's observers")
        withObservationTracking { _ = store.unit("box-b", "b") } onChange: { otherUnit += 1 }
        withObservationTracking { _ = store.unit("box-a", "a") } onChange: { sameUnit += 1 }
        store.apply(.host(id: "box-a", status: HostStatus(id: "box-a", reachable: true, units: [Unit(name: "a", activity: "working"), Unit(name: "c")]), ts: 5))
        check(otherUnit == 1 && sameUnit == 2 && store.unit("box-a", "a")?.activity == "working", "One unit changing leaves other units' observers alone")
        check(store.historyCount == 0)
        store.frames["box-b"]?.history = [HistoryEntry(id: "h-1", role: "orchestrator"), HistoryEntry(id: "h-2", role: "lane")]
        check(store.historyCount == 1, "The sidebar never counts finished lanes")
        check(store.units.map(\.1.name) == ["a", "c", "b"])
        store.frames["box-b"]?.units = []
        check(store.units.map(\.1.name) == ["a", "c"], "Direct frame edits keep the unit list consistent")
    }

    @MainActor static func testHistoryAbsentFromFramesIsFetchedOnceAndKept() async {
        let runner = DataRunner(); runner.history = ["closed-1"]
        let store = AirshipStore(env: [:], runner: runner, feedsEnabled: true)
        defer { store.shutdown() }
        func settle() async { for _ in 0..<200 where store.frames["box-b"]?.history == nil || store.frames["box-b"]?.history?.count != runner.history.count { try? await Task.sleep(nanoseconds: 5_000_000) } }
        store.apply(.host(id: "box-b", status: HostStatus(id: "box-b", reachable: true, units: [Unit(name: "worker", unit_id: "u1")]), ts: 1))
        await settle()
        check(store.frames["box-b"]?.history?.map(\.id) == ["closed-1"])
        store.apply(.host(id: "box-b", status: HostStatus(id: "box-b", reachable: true, metrics: HostMetrics(load1: 3), units: [Unit(name: "worker", unit_id: "u1")]), ts: 2))
        check(store.frames["box-b"]?.history?.map(\.id) == ["closed-1"], "Frames without history keep the fetched rows")
        check(runner.heads().filter { $0 == "history ls" }.count == 1, "Unchanged units never refetch history")
        runner.history = ["closed-1", "u1"]
        store.apply(.host(id: "box-b", status: HostStatus(id: "box-b", reachable: true, units: []), ts: 3))
        await settle()
        check(store.frames["box-b"]?.history?.count == 2, "A closed unit refreshes history")
        store.apply(.host(id: "box-a", status: HostStatus(id: "box-a", reachable: true, units: [], history: [HistoryEntry(id: "inline")]), ts: 1))
        check(store.frames["box-a"]?.history?.map(\.id) == ["inline"])
        check(runner.calls.filter { $0.first == "history" }.count == 2, "Hosts that still send history are never asked again")
    }

    private static func decoded<T: Decodable>(_ type: T.Type, _ json: String) throws -> T { try JSONDecoder().decode(type, from: Data(json.utf8)) }

    @MainActor static func testHeldLanesKeepARowWithTheirReasonAndActions() async throws {
        let runner = DataRunner()
        let store = AirshipStore(env: [:], runner: runner)
        defer { store.shutdown() }
        func lane(_ name: String, _ held: String) -> String {
            #"{"name":"\#(name)","unit_id":"u-\#(name)","role":"lane","runtime":"example","activity":"stopped","phase":"stopped","owner":"u-planner","lane":{"status":"needs_input","no_checks":false,"held":\#(held)}}"#
        }
        let lanes = [lane("cut", #"{"reason":"interrupted","message":"Stopped early."}"#), lane("jam", #"{"reason":"close_failed","message":"Could not move to history: busy"}"#),
                     lane("later", #"{"reason":"new_kind","message":"Look here"}"#), lane("ready", "null")]
        let status = try decoded(HostStatus.self, #"{"id":"box-a","reachable":true,"units":[{"name":"planner","unit_id":"u-planner","role":"orchestrator","activity":"idle","phase":"live"},"# + lanes.joined(separator: ",") + "]}")
        store.apply(.host(id: "box-a", status: status, ts: 1))
        let rows = SidebarTree.tree("box-a", store).rows(expanded: ["box-a:planner"])
        check(rows.map(\.unit.displayName) == ["planner", "cut", "jam", "later"] && rows.dropFirst().allSatisfy { $0.depth == 1 }, "Held lanes stay under their orchestrator")
        check(rows[1].hold?.detail == "Stopped early." && rows[2].hold?.detail == "Could not move to history: busy" && rows[3].hold?.detail == "Look here")
        check(rows.map { $0.hold?.needsRestart } == [nil, true, true, false])
        check(Set(rows.compactMap { $0.hold?.label }).count == 3, "Each reason reads differently")
        await UnitActions.run("box-a", rows[1].unit, store, closing: true)
        check(runner.calls == [["close", "u-cut"]])
    }

    @MainActor static func testHistoryRowsShowTheRecordedResult() throws {
        func row(_ json: String) throws -> HistoryRow { HistoryRow(host: "box-a", entry: try decoded(HistoryEntry.self, json)) }
        let failed = try row(#"{"id":"h-1","name":"a","role":"lane","exit":null,"result":{"status":"failed","summary":"Checks failed"}}"#)
        check(failed.entry?.failed == true && failed.detail == "Checks failed")
        let recovered = try row(#"{"id":"h-2","name":"b","role":"lane","exit":1,"result":{"status":"done","summary":"","blocked":[]}}"#)
        check(recovered.entry?.failed == false && recovered.questions.isEmpty, "The recorded result outranks the exit code")
        let old = try row(#"{"id":"h-3","name":"c","exit":2,"last_line":"boom","result":null}"#)
        check(old.entry?.failed == true && old.detail == "boom", "Records without a result keep using the exit code")
        let asked = try row(#"{"id":"h-4","name":"d","result":{"status":"blocked","summary":"stuck","blocked":[{"question":"Which port?","recommend":"8080"},{"question":"Ship it?","recommend":""}]}}"#)
        check(asked.entry?.failed == false && asked.questions == ["Which port? — recommend: 8080", "Ship it?"])
    }

    @MainActor static func testStoppingAnOrchestratorNamesInterruptedAndAskingLanes() async throws {
        let runner = DataRunner()
        let store = AirshipStore(env: [:], runner: runner)
        defer { store.shutdown() }
        let planner = Unit(name: "planner", role: "orchestrator", unit_id: "u-planner")
        runner.reply("stop", .success(try decoded(JSONValue.self, #"{"unit":"box-a:planner","interrupted_lanes":[{"unit":"box-a:cut","reason":"Stopped early."}],"asking_lanes":[{"unit":"box-a:asks","reason":"Which port?"}]}"#)))
        await UnitActions.run("box-a", planner, store, closing: false)
        let hint = store.toast?.hint ?? ""
        check(hint.contains("cut") && hint.contains("asks") && hint.contains("Which port?"), "The result names both lanes and the question")
        check(store.toast?.undo != nil && store.toast?.error == false)
        runner.reply("stop", .success(try decoded(JSONValue.self, #"{"unit":"box-a:planner"}"#)))
        await UnitActions.run("box-a", planner, store, closing: false)
        check(store.toast?.hint?.isEmpty == false && LaneOutcome(.object([:])).hint == nil, "A plain stop keeps its usual hint")
    }

    @MainActor static func testOpeningHistoryLoadsRowsBeyondTheFrame() async {
        let runner = DataRunner()
        let store = AirshipStore(env: [:], runner: runner, feedsEnabled: true)
        defer { store.shutdown() }
        func entries(_ range: ClosedRange<Int>) -> [HistoryEntry] { range.reversed().map { HistoryEntry(id: "h-\($0)", name: "n", closed: Double($0)) } }
        func records(_ range: ClosedRange<Int>) -> Envelope {
            .success(.object(["records": .array(range.reversed().map { .object(["id": .string("h-\($0)"), "closed": .number(Double($0))]) })]))
        }
        func frame(_ rows: [HistoryEntry], _ ts: Double) { store.apply(.host(id: "box-b", status: HostStatus(id: "box-b", reachable: true, units: [], history: rows), ts: ts)) }
        func ids() -> [String] { (store.frames["box-b"]?.history ?? []).compactMap(\.id) }
        func names(_ range: ClosedRange<Int>) -> [String] { range.reversed().map { "h-\($0)" } }
        func settle(_ expected: [String]) async { for _ in 0..<200 where ids() != expected { try? await Task.sleep(nanoseconds: 5_000_000) } }
        func reads() -> Int { runner.heads().filter { $0 == "history ls" }.count }
        frame(entries(31...50), 1)
        check(ids() == names(31...50) && reads() == 0, "Frames alone never read history")
        runner.reply("history ls", records(1...50))
        store.loadHistory(["box-b", "box-gone"])
        await settle(names(1...50))
        check(ids() == names(1...50) && reads() == 1, "Opening the pane reads older rows once per answering host")
        frame(entries(32...51), 2)
        check(ids() == names(1...51) && reads() == 1, "A later frame keeps the loaded rows")
        frame(entries(32...51).filter { $0.id != "h-40" }, 3)
        check(!ids().contains("h-40") && ids().contains("h-31"), "A row removed from the frame's window is removed")
        runner.reply("history ls", records(1...90))
        frame(entries(71...90), 4)
        await settle(names(1...90))
        check(ids() == names(1...90) && reads() == 2, "A frame that skipped rows reads them again")
        runner.delay = 50_000_000
        store.loadHistory(["box-b"])
        frame(entries(72...91), 5)
        try? await Task.sleep(nanoseconds: 200_000_000)
        check(ids() == names(1...91) && reads() == 3, "A read that started before a frame does not drop its newest row")
    }

    @MainActor static func testTransientReadFailuresAreRetriedWithBackoff() async {
        let runner = DataRunner(); runner.history = ["closed-1"]; runner.timeOut("history ls")
        let store = AirshipStore(env: [:], runner: runner, feedsEnabled: true)
        store.apply(.host(id: "box-b", status: HostStatus(id: "box-b", reachable: true, units: [Unit(name: "worker", unit_id: "u1")]), ts: 1))
        for _ in 0..<50 where runner.heads().filter({ $0 == "history ls" }).count < 1 { try? await Task.sleep(nanoseconds: 5_000_000) }
        try? await Task.sleep(nanoseconds: 300_000_000)
        check(runner.heads().filter { $0 == "history ls" }.count == 1 && store.frames["box-b"]?.history == nil, "A timed-out history read backs off before it is retried")
        for _ in 0..<400 where store.frames["box-b"]?.history == nil { try? await Task.sleep(nanoseconds: 5_000_000) }
        check(store.frames["box-b"]?.history?.map(\.id) == ["closed-1"] && runner.heads().filter { $0 == "history ls" }.count == 2, "The history list recovers from one timed-out read without a unit change")
        runner.timeOut("history ls")
        store.apply(.hostError(id: "box-b", error: BriefError(code: "unreachable", message: "offline"), ts: 2))
        store.apply(.host(id: "box-b", status: HostStatus(id: "box-b", reachable: true, units: [Unit(name: "worker", unit_id: "u1")]), ts: 3))
        for _ in 0..<600 where runner.heads().filter({ $0 == "history ls" }).count < 4 { try? await Task.sleep(nanoseconds: 5_000_000) }
        check(runner.heads().filter { $0 == "history ls" }.count == 4, "A host that reconnects is asked for its history again")
        store.shutdown()

        let launch = DataRunner(); launch.timeOut("version"); launch.timeOut("host ls")
        let cold = AirshipStore(env: [:], runner: launch)
        await cold.launch()
        check(cold.cliVersion == Schema.minCLI && launch.heads().filter { $0 == "version" }.count == 2 && cold.connectionFailure == nil, "A timed-out version read is retried before the connection is failed")
        check(cold.inventory.isEmpty && launch.heads().filter { $0 == "host ls" }.count == 1, "The first inventory read timed out")
        for _ in 0..<600 where cold.inventory.isEmpty { try? await Task.sleep(nanoseconds: 5_000_000) }
        check(cold.inventory.compactMap(\.id) == ["box-a", "box-b"] && launch.heads().filter { $0 == "host ls" }.count == 2, "Launch reads that timed out are retried without a manual reconnect")
        try? await Task.sleep(nanoseconds: 1_300_000_000)
        check(launch.heads().filter { $0 == "host ls" }.count == 2 && launch.heads().filter { $0 == "framework describe" }.count == 2, "A loaded launch is not read again")
        cold.shutdown()
    }

    @MainActor static func testDraftsAreStoredPerConversationDebouncedAndMigrated() async throws {
        let suite = "airship-data-drafts-" + UUID().uuidString
        let defaults = UserDefaults(suiteName: suite)!
        defer { defaults.removePersistentDomain(forName: suite) }
        let legacy = ["box-a|old": ConversationDrafts.Draft(text: "Legacy text"), "box-b|other": ConversationDrafts.Draft(text: "Other")]
        defaults.set(try JSONEncoder().encode(legacy), forKey: DraftWriter.legacyKey)
        let drafts = ConversationDrafts(defaults: defaults); drafts.configure(durable: true)
        check(defaults.data(forKey: DraftWriter.legacyKey) == nil, "The single blob is split once")
        check(defaults.stringArray(forKey: DraftWriter.indexKey) == ["box-a|old", "box-b|other"])
        check(drafts.get("box-a|old").text == "Legacy text")
        let untouched = defaults.data(forKey: DraftWriter.storageKey("box-b|other"))
        for count in 1...50 { drafts.put(.init(text: String(repeating: "x", count: count)), key: "box-a|new") }
        check(drafts.get("box-a|new").text.count == 50, "Reads see the newest text immediately")
        check(defaults.data(forKey: DraftWriter.storageKey("box-a|new")) == nil, "Keystrokes never write synchronously")
        for _ in 0..<200 where defaults.data(forKey: DraftWriter.storageKey("box-a|new")) == nil { try await Task.sleep(nanoseconds: 10_000_000) }
        let saved = try JSONDecoder().decode(ConversationDrafts.Draft.self, from: defaults.data(forKey: DraftWriter.storageKey("box-a|new")) ?? Data())
        check(saved.text.count == 50, "One debounced write carries the last value")
        check(defaults.data(forKey: DraftWriter.storageKey("box-b|other")) == untouched, "Other conversations are not rewritten")
        check(defaults.stringArray(forKey: DraftWriter.indexKey) == ["box-a|new", "box-a|old", "box-b|other"])
        drafts.put(.init(text: "Unflushed"), key: "box-a|new")
        let sibling = ConversationDrafts(defaults: defaults); sibling.configure(durable: true)
        check(sibling.get("box-a|new").text == "Unflushed", "A second reader sees pending writes")
        check(sibling.recoverable(excluding: "box-a|new").map(\.id) == ["box-a|old", "box-b|other"])
        let mock = ConversationDrafts(defaults: defaults); mock.configure(durable: false)
        mock.put(.init(text: "Synthetic"), key: "box-a|mock"); mock.flush()
        check(defaults.data(forKey: DraftWriter.storageKey("box-a|mock")) == nil, "Mock drafts stay in memory")
        check(mock.get("box-a|old").text.isEmpty)
    }
    @MainActor static func testRealProcessLaunchIsParallelStableAndSelfHealing() async throws {
        let dir = try scratch(); defer { try? FileManager.default.removeItem(at: dir) }
        let script = dir.appendingPathComponent("airship"), calls = dir.appendingPathComponent("calls"), down = dir.appendingPathComponent("down")
        let frame = #"{"schema":"airship/v1","event":{"type":"host","host":"box-a","ts":1,"data":{"id":"box-a","label":"Box A","reachable":true,"units":[{"name":"worker","unit_id":"u1","activity":"idle"}],"history":[]}}}"#
        let unavailable = #"{"schema":"airship/v1","ok":false,"command":"status","error":{"kind":"unavailable","code":"service_unavailable","message":"host service transport failed (disconnected)","details":{"retryable":true}}}"#
        func ok(_ data: String) -> String { "printf '%s\\n' " + Shell.q(#"{"schema":"airship/v1","ok":true,"data":"# + data + "}") }
        let body = """
        #!/bin/sh
        printf '%s\\n' "$*" >> \(Shell.q(calls.path))
        case "$*" in
        status*--watch*)
          if [ -f \(Shell.q(down.path)) ]; then printf '%s\\n' \(Shell.q(unavailable)); exit 1; fi
          /bin/sleep 0.1
          printf '%s\\n' \(Shell.q(frame))
          while IFS= read -r line; do
            if [ -f \(Shell.q(down.path)) ]; then printf '%s\\n' \(Shell.q(unavailable)); exit 1; fi
            printf '%s\\n' \(Shell.q(frame))
          done ;;
        version*) \(ok(#"{"version":"1.0.0","schema":"airship/v1"}"#)) ;;
        doctor*) /bin/sleep 0.8; \(ok(#"{"checks":[]}"#)) ;;
        host\\ ls*) /bin/sleep 0.05; \(ok(#"{"hosts":[{"id":"box-a","local":true}]}"#)) ;;
        *) \(ok("{}")) ;;
        esac

        """
        try body.write(to: script, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: script.path)
        func watches() -> Int { ((try? String(contentsOf: calls, encoding: .utf8)) ?? "").split(separator: "\n").filter { $0.contains("--watch") }.count }
        let store = AirshipStore(env: ["AIRSHIP_CLI": script.path], snapshotDirectory: dir.appendingPathComponent("Snapshots"))
        check(store.cli.path == script.path && !store.mock)
        var flips = 0, wasConnected = false
        let watcher = Task { @MainActor in
            while !Task.isCancelled {
                if wasConnected, store.connection != .connected { flips += 1 }
                wasConnected = store.connection == .connected
                try? await Task.sleep(nanoseconds: 2_000_000)
            }
        }
        let start = Date()
        let launch = Task { await store.launch() }
        let loaded = try await FixtureEvent.waitUntil { store.units.count == 1 && store.feedUp }
        let firstRows = Date().timeIntervalSince(start)
        check(loaded && firstRows < 0.7, "Cold launch including feed startup must beat the 0.8 s doctor read: \(firstRows)")
        await launch.value
        let complete = Date().timeIntervalSince(start)
        check(complete < 1.6, "Startup reads overlap the slow doctor read: \(complete)")
        try await Task.sleep(nanoseconds: 300_000_000)
        check(flips == 0, "Launch never drops back to reconnecting")
        check(watches() == 1, "Launch starts exactly one feed process")
        let log = try String(contentsOf: calls, encoding: .utf8)
        check(!log.contains("service status") && !log.contains("service ensure"))
        check(store.connection == .connected && store.canMutate("box-a") && store.inventory.first?.id == "box-a")
        store.wake(); store.visibility(false); store.visibility(true)
        let restarted = try await FixtureEvent.waitUntil { watches() >= 2 }
        try await Task.sleep(nanoseconds: 300_000_000)
        check(restarted && watches() == 2 && flips == 0 && store.connection == .connected && store.units.count == 1, "Wake swaps the feed process without a visible disconnect")
        FileManager.default.createFile(atPath: down.path, contents: nil)
        let stopDeadline = ContinuousClock.now + .seconds(3)
        store.refresh()
        let stopped = try await FixtureEvent.waitUntil(by: stopDeadline) { !store.feedUp }
        check(stopped && !store.feedUp && store.connection != .connected && !store.canMutate("box-a"), "A stopped service is noticed")
        check(store.units.count == 1 && store.frames["box-a"]?.label == "Box A", "Rows stay visible while the service is away")
        try FileManager.default.removeItem(at: down)
        let recovery = ContinuousClock.now
        let connected = try await FixtureEvent.waitUntil(by: recovery + .seconds(8)) { store.feedUp && store.connection == .connected && store.canMutate("box-a") }
        let healed = recovery.duration(to: .now)
        check(connected && store.connectionFailure == nil, "The feed reconnects by itself when the service returns: \(healed)")
        watcher.cancel()
        store.shutdown()
        let cachedStart = Date()
        let cached = AirshipStore(env: ["AIRSHIP_CLI": script.path], snapshotDirectory: dir.appendingPathComponent("Snapshots"))
        let cachedInit = Date().timeIntervalSince(cachedStart)
        await cached.settleRestoration()
        let cachedRows = Date().timeIntervalSince(cachedStart)
        check(cached.units.count == 1 && cached.label("box-a") == "Box A" && cached.isStale("box-a"), "The last snapshot is available without starting a process")
        cached.shutdown()
        print(String(format: "Launch timings: store init %.1f ms, cached rows %.0f ms, first live rows %.0f ms, startup reads complete %.0f ms, service recovery \(healed)", cachedInit * 1000, cachedRows * 1000, firstRows * 1000, complete * 1000))
    }

    @MainActor static func testTypingStaysInMemoryUntilThreadSwitchOrQuit() {
        final class HeldDefaults: UserDefaults {
            let gate = DispatchSemaphore(value: 0)
            override func set(_ value: Any?, forKey key: String) {
                if key == DraftWriter.storageKey("box-a|alpha"), data(forKey: key) == nil {
                    precondition(gate.wait(timeout: .now() + 5) == .success, "Navigation must not wait for the writer")
                }
                super.set(value, forKey: key)
            }
        }
        let suite = "airship-data-typing-" + UUID().uuidString
        let defaults = HeldDefaults(suiteName: suite)!
        defer { defaults.removePersistentDomain(forName: suite) }
        let store = AirshipStore(env: [:], runner: DataRunner(), preferences: defaults)
        store.chat = ChatSession(draftPreferences: defaults)
        func saved(_ key: String) -> ConversationDrafts.Draft? {
            defaults.data(forKey: DraftWriter.storageKey(key)).flatMap { try? JSONDecoder().decode(ConversationDrafts.Draft.self, from: $0) }
        }
        store.openTerminal("box-a", "alpha")
        for count in 1...40 { store.chat.draft = String(repeating: "a", count: count) }
        check(saved("box-a|alpha") == nil, "Typing only touches memory")
        store.openTerminal("box-a", "beta")
        check(saved("box-a|alpha") == nil, "A switch can finish before disk writes")
        check(store.chat.draft.isEmpty, "The next thread starts with its own draft")
        for count in 1...12 { store.chat.draft = String(repeating: "b", count: count) }
        check(saved("box-a|beta") == nil, "Typing in the next thread stays in memory")
        store.terminalModes["box-a|beta"] = true
        check(saved("box-a|beta") == nil && store.chat.draft.count == 12, "Switching to Terminal keeps the draft while the writer is held")
        store.openTerminal("box-a", "alpha")
        check(store.chat.draft.count == 40, "Returning restores the draft while the writer is held")
        defaults.gate.signal()
        store.chat.draft = "Unsaved at quit"
        store.shutdown()
        check(saved("box-a|alpha")?.text == "Unsaved at quit", "Quitting writes the last keystroke")
        check(saved("box-a|beta")?.text.count == 12, "Quitting also drains the previous conversation")
    }

    @MainActor static func main() async throws {
        _ = NSApplication.shared
        let titleRunner = DataRunner()
        let titleStore = AirshipStore(env: ["AIRSHIP_MOCK": "1"], runner: titleRunner, feedsEnabled: false)
        let titled = Unit(title: "Automatic title", title_source: "local", name: "stable-unit", runtime: "codex", unit_id: "stable-id")
        titleStore.frames["box-a"] = HostStatus(id: "box-a", units: [titled])
        let renamed = await titleStore.rename(titled, host: "box-a", to: "Chosen title")
        check(renamed.succeeded && titleRunner.calls.contains(["title", "stable-id", "Chosen title", "--expected-session", ""]))
        check(titleStore.frames["box-a"]?.units?.first?.displayName == "stable-unit")
        check(titleStore.frames["box-a"]?.units?.first?.visibleTitle == "Chosen title")
        _ = await titleStore.rename(titled, host: "box-a", to: "")
        check(titleRunner.calls.contains(["title", "stable-id", "--clear", "--expected-session", ""]))
        titleRunner.delay = 50_000_000
        let late = Task { await titleStore.rename(titled, host: "box-a", to: "Stale title") }
        try await Task.sleep(nanoseconds: 10_000_000)
        var replacement = titled
        replacement.session_id = "replacement"
        replacement.title = "Replacement conversation"
        titleStore.frames["box-a"]?.units = [replacement]
        _ = await late.value
        check(titleStore.frames["box-a"]?.units?.first?.title == "Replacement conversation")
        let oldService = AirshipStore(env: [:], runner: titleRunner, feedsEnabled: false)
        let beforeUnsupported = titleRunner.calls.count
        let unsupported = await oldService.rename(titled, host: "box-a", to: "Unavailable")
        check(unsupported.code == "unsupported" && titleRunner.calls.count == beforeUnsupported)
        oldService.shutdown(); titleStore.shutdown()
        await testDeadHostNeverStarvesOtherHostsOrKinds()
        try await testSlowReadTimesOutQuicklyWithoutBlockingAnotherHost()
        try testSnapshotCacheRoundTripsPerHostAndMockWritesNothing()
        await testTransientReadFailuresAreRetriedWithBackoff()
        try await testStoreShowsCachedSnapshotAsStaleThenLiveData()
        try await testStartupWhileCacheReadIsHeld()
        try await testObsoleteStartupReads()
        await testLaunchReadsRunInParallelWithoutPrechecks()
        await testFrameworkChangesDuringLaunch()
        await testUnavailableServiceIsEnsuredOnceThenReadsRepeat()
        testUnreachableHostKeepsLastRowsAndRecovers()
        testHostShowsAppliedModeUntilTheChosenOneArrives()
        await testChosenModeIsReadAgainWhileFramesStayTheSame()
        await testPartialHostChangeReadsTheInventory()
        testOnlyRetryableServiceFailuresRepeatReads()
        try testAnsweredStatusErrorIsNotReportingRatherThanOffline()
        try await testOmittedQueueIsReadInsteadOfTreatedAsEmpty()
        try await testOmittedQueueFollowsItsRevisionAndRetries()
        testOneHostUpdateDoesNotInvalidateOtherHostsOrUnitList()
        testBatchHealthAndCompletionDeadlines()
        await testHistoryAbsentFromFramesIsFetchedOnceAndKept()
        try await testHeldLanesKeepARowWithTheirReasonAndActions()
        try testHistoryRowsShowTheRecordedResult()
        try await testStoppingAnOrchestratorNamesInterruptedAndAskingLanes()
        await testOpeningHistoryLoadsRowsBeyondTheFrame()
        try await testDraftsAreStoredPerConversationDebouncedAndMigrated()
        testTypingStaysInMemoryUntilThreadSwitchOrQuit()
        try await testRealProcessLaunchIsParallelStableAndSelfHealing()
        print("App data path checks passed: \(checks)")
    }
}
