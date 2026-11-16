import AppKit
import Observation

private final class DataRunner: CLIRunner, @unchecked Sendable {
    let path: String? = "/synthetic/airship"
    private let lock = NSLock()
    private var recorded: [[String]] = []
    private var running = 0
    private var peak = 0
    var serviceDown = false
    var delay: UInt64 = 0
    var history: [String] = []
    var calls: [[String]] { lock.withLock { recorded } }
    var maxConcurrent: Int { lock.withLock { peak } }
    func heads() -> [String] { calls.map { $0.prefix(2).joined(separator: " ") } }
    func run(_ args: [String], host: String?, timeout: TimeInterval?) async -> Envelope {
        let down = lock.withLock { () -> Bool in
            recorded.append(args); running += 1; peak = max(peak, running)
            return serviceDown
        }
        if delay > 0 { try? await Task.sleep(nanoseconds: delay) }
        defer { lock.withLock { running -= 1 } }
        switch args.prefix(2).joined(separator: " ") {
        case "version": return .success(.object(["version": .string(Schema.minCLI), "schema": .string(Schema.id)]))
        case "service ensure":
            lock.withLock { serviceDown = false }
            return .success(.object(["ready": .bool(true)]))
        case "host ls":
            if down { return .local("service_unavailable", "host service transport failed (disconnected)") }
            return .success(.object(["hosts": .array([.object(["id": .string("box-a"), "local": .bool(true)]), .object(["id": .string("box-b")])])]))
        case "history ls":
            return .success(.object(["records": .array(history.map { .object(["id": .string($0), "name": .string($0)]) })]))
        default: return .success()
        }
    }
    func spawnDetached(_ args: [String], host: String?, log: String) -> Envelope { .success() }
}

@main struct AppDataHarness {
    nonisolated(unsafe) static var checks = 0
    static func check(_ value: @autoclosure () -> Bool, _ label: String = "", line: Int = #line) { precondition(value(), "AppDataHarness line \(line) " + label); checks += 1 }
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
        try "#!/bin/sh\ncase \"$*\" in *status*box-dead*) exec /bin/sleep 30;; esac\nprintf '%s\\n' '{\"schema\":\"airship/v1\",\"ok\":true,\"data\":{}}'\n".write(to: script, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: script.path)
        let cli = CLI(path: script.path)
        let stuck = (0..<6).map { _ in Task { await cli.run(["status"], host: "box-dead", timeout: 1.5) } }
        try await Task.sleep(nanoseconds: 100_000_000)
        let start = Date()
        let healthy = await cli.run(["status"], host: "box-a")
        let send = await cli.run(["send", "worker", "--text", "hello"], host: "box-dead", timeout: 30)
        check(healthy.succeeded && send.succeeded)
        check(Date().timeIntervalSince(start) < 1.0, "A dead host's reads never delay another host")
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
        cache.remove(host: "box/b"); cache.flush()
        check(SnapshotCache(directory: dir.appendingPathComponent("Snapshots")).load().hosts["box/b"] == nil)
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
        first.apply(.host(id: "box-b", status: HostStatus(id: "box-b", reachable: true, units: [Unit(name: "remote")]), ts: 1))
        first.apply(.hostError(id: "box-b", error: BriefError(code: "unreachable", message: "offline"), ts: 2))
        first.shutdown()
        let second = AirshipStore(env: [:], runner: runner, feedsEnabled: true, snapshotDirectory: dir)
        check(second.hosts == ["box-a", "box-b"])
        check(second.units.map(\.1.name) == ["worker", "remote"])
        check(second.localHost == "box-a")
        check(second.frames["box-b"]?.error == nil, "Only the last good frame is cached")
        check(second.isStale("box-a") && !second.canMutate("box-a"), "Cached rows are shown but never trusted for actions")
        second.apply(.host(id: "box-a", status: HostStatus(id: "box-a", reachable: true, units: [Unit(name: "fresh")]), ts: 5))
        check(second.units.map(\.1.name) == ["fresh", "remote"])
        check(!(second.isStale("box-a")))
        second.shutdown()
        let mock = AirshipStore(env: ["AIRSHIP_MOCK": "1"], snapshotDirectory: dir.appendingPathComponent("mock"))
        mock.apply(.host(id: "studio", status: HostStatus(id: "studio", reachable: true), ts: 1))
        mock.shutdown()
        check(!FileManager.default.fileExists(atPath: dir.appendingPathComponent("mock").path), "Mock mode writes no durable state")
    }

    @MainActor static func testLaunchReadsRunInParallelWithoutPrechecks() async {
        let runner = DataRunner(); runner.delay = 50_000_000
        let store = AirshipStore(env: [:], runner: runner)
        let start = Date()
        await store.launch()
        check(Date().timeIntervalSince(start) < 0.19, "Four 50 ms reads finish together, not in series")
        check(Set(runner.heads()) == ["version", "doctor", "host ls", "framework describe"])
        check(runner.calls.count == 4)
        check(runner.maxConcurrent >= 3)
        check(store.inventory.compactMap(\.id) == ["box-a", "box-b"]); check(store.cliVersion == Schema.minCLI)
        store.shutdown()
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
        store.apply(.beat(id: "box-a", ts: 4)); store.feedState(true)
        check(store.connection == .connected); check(store.canMutate("box-a"), "The feed returning restores actions without a manual reconnect")
    }

    @MainActor static func testOneHostUpdateDoesNotInvalidateOtherHostsOrUnitList() {
        let store = AirshipStore(env: [:], runner: DataRunner())
        defer { store.shutdown() }
        store.apply(.host(id: "box-a", status: HostStatus(id: "box-a", reachable: true, metrics: HostMetrics(load1: 1), units: [Unit(name: "a")]), ts: 1))
        store.apply(.host(id: "box-b", status: HostStatus(id: "box-b", reachable: true, units: [Unit(name: "b")]), ts: 1))
        var otherHost = 0, sameHost = 0, unitList = 0, hostList = 0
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
    @MainActor static func main() async throws {
        _ = NSApplication.shared
        await testDeadHostNeverStarvesOtherHostsOrKinds()
        try await testSlowReadTimesOutQuicklyWithoutBlockingAnotherHost()
        try testSnapshotCacheRoundTripsPerHostAndMockWritesNothing()
        try await testStoreShowsCachedSnapshotAsStaleThenLiveData()
        await testLaunchReadsRunInParallelWithoutPrechecks()
        await testUnavailableServiceIsEnsuredOnceThenReadsRepeat()
        testUnreachableHostKeepsLastRowsAndRecovers()
        testOneHostUpdateDoesNotInvalidateOtherHostsOrUnitList()
        await testHistoryAbsentFromFramesIsFetchedOnceAndKept()
        try await testDraftsAreStoredPerConversationDebouncedAndMigrated()
        print("App data path checks passed: \(checks)")
    }
}
