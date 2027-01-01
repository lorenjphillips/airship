import Foundation
import Observation

struct LaunchModel: Codable, Equatable, Identifiable, Sendable {
    var id: String?
    var label: String?
    var provider: String?
    var provider_name: String?
    var efforts: [String]?
    var hidden: Bool?
    var choiceID: String { (provider ?? "").isEmpty ? id ?? "" : (provider ?? "") + "\u{1f}" + (id ?? "") }
    var name: String {
        let text = label?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        return !text.isEmpty && text != id ? text : ModelDisplay.readable(id ?? "")
    }
}

struct LaunchAgent: Codable, Equatable, Sendable {
    var runtime: String?
    var account: String?
    var label: String?
    var installed: Bool?
    var signed_in: Bool?
    var version: String?
    var default_model: String?
    var default_provider: String?
    var default_effort: String?
    var models: [LaunchModel]?

    var accountName: String { AccountID.name(account ?? "") }
    var usable: Bool { installed != false && (signed_in != false || !(default_provider ?? "").isEmpty) }
    func model(_ id: String, provider: String = "") -> LaunchModel? { models?.first { $0.id == id && ($0.provider ?? "") == provider } }
}

struct LaunchCapacity: Codable, Equatable, Sendable {
    var slots: Int?
    var used: Int?
    var free: Bool { slots.map { ($0 - (used ?? 0)) > 0 } ?? true }
}

struct LaunchLast: Codable, Equatable, Sendable {
    var cwd: String?
    var runtime: String?
    var account: String?
    var model: String?
    var effort: String?
}

struct LaunchHost: Codable, Equatable, Sendable {
    var host: String?
    var reachable: Bool?
    var accepts: [String]?
    var capacity: LaunchCapacity?
    var agents: [LaunchAgent]?
    var last: LaunchLast?
    var roster_at: Double?
    var error: CLIError?

    var isReachable: Bool { reachable != false }
    func agents(runtime: String) -> [LaunchAgent] { (agents ?? []).filter { $0.runtime == runtime } }
    func agent(runtime: String, account: String) -> LaunchAgent? {
        let rows = agents(runtime: runtime)
        return rows.first { $0.accountName == AccountID.name(account) } ?? (account.isEmpty ? rows.first : nil)
    }
    var runtimes: [String] {
        var seen = Set<String>()
        return (agents ?? []).compactMap(\.runtime).filter { seen.insert($0).inserted }
    }
}

struct LaunchOptionsData: Codable, Sendable { var hosts: [LaunchHost]? }

struct ProjectEntry: Codable, Equatable, Sendable {
    var host: String?
    var path: String?
    var name: String?
    var repository: Bool?
    var branch: String?
    var last_used: Double?
    var uses: Int?
    var last: LaunchLast?

    var runtime: String? { last?.runtime }
    var account: String? { last?.account }
    var model: String? { last?.model }
    var effort: String? { last?.effort }
}

struct ProjectsData: Codable, Equatable, Sendable { var projects: [ProjectEntry]? }

struct AccountWindow: Codable, Equatable, Sendable {
    var id: String?
    var used_percent: Double?
    var resets_at: Double?
    var window_minutes: Double?
    var observed_at: Double?
    var state: String?

    var fullUntil: Double? { (used_percent ?? 0) >= 100 ? resets_at : nil }

    func isNewer(than other: AccountWindow, at now: Double) -> Bool {
        (observed_at ?? 0) > (other.observed_at ?? 0) && resets_at.map { $0 > now } != false
    }
}

struct RuntimeAccount: Codable, Equatable, Identifiable, Sendable {
    var id: String?
    var runtime: String?
    var name: String?
    var home: String?
    var `default`: Bool?
    var signed_in: Bool?
    var email: String?
    var plan: String?
    var windows: [AccountWindow]?
    var exhausted_until: Double?

    var displayName: String { name ?? AccountID.name(id ?? "") }
    var usedPercent: Double { (windows ?? []).compactMap(\.used_percent).max() ?? 0 }
    func exhausted(at now: Double = Date().timeIntervalSince1970) -> Bool { exhausted_until.map { $0 > now } ?? false }
    var identity: String { [email, plan?.capitalized].compactMap { $0 }.filter { !$0.isEmpty }.joined(separator: " · ") }

    mutating func keepUnread(from kept: RuntimeAccount, at now: Double) {
        let read = windows ?? [], cached = kept.windows ?? []
        let merged = read.map { window in
            cached.first { $0.id == window.id && $0.isNewer(than: window, at: now) } ?? window
        } + cached.filter { old in !read.contains { $0.id == old.id } }
        let limits = [unexplainedLimit, kept.unexplainedLimit].compactMap { $0 } + merged.compactMap(\.fullUntil)
        windows = merged
        exhausted_until = limits.filter { $0 > now }.max()
        plan = plan ?? kept.plan
    }

    private var unexplainedLimit: Double? {
        exhausted_until.flatMap { limit in
            (windows ?? []).compactMap(\.fullUntil).contains { abs($0 - limit) < 1 } ? nil : limit
        }
    }
}

struct AccountsData: Codable, Sendable {
    var accounts: [RuntimeAccount]?
    var complete: Bool?
}

enum AccountID {
    static func name(_ id: String) -> String {
        guard let colon = id.firstIndex(of: ":") else { return id }
        return String(id[id.index(after: colon)...])
    }
    static func runtime(_ id: String) -> String? {
        guard let colon = id.firstIndex(of: ":") else { return nil }
        return String(id[..<colon])
    }
    static func make(runtime: String, name: String) -> String { runtime + ":" + (name.isEmpty ? "default" : name) }
}

struct LaunchSnapshot: Codable, Equatable, Sendable {
    var hosts: [LaunchHost] = []
    var projects: [ProjectEntry] = []
    var accounts: [String: [RuntimeAccount]] = [:]
    var last: LaunchTarget?

    mutating func restrict(to members: Set<String>) {
        hosts.removeAll { !members.contains($0.host ?? "") }
        projects.removeAll { !members.contains($0.host ?? "") }
        accounts = accounts.filter { members.contains($0.key) }
    }

    mutating func merge(hosts fresh: [LaunchHost]) {
        var merged: [LaunchHost] = []
        var seen = Set<String>()
        for row in fresh {
            guard let id = row.host, seen.insert(id).inserted else { continue }
            if row.isReachable && row.agents != nil { merged.append(row); continue }
            var kept = hosts.first { $0.host == id } ?? row
            kept.reachable = row.reachable ?? false
            kept.error = row.error
            merged.append(kept)
        }
        hosts = merged
    }

    mutating func merge(projects fresh: [ProjectEntry], answered: Set<String>) {
        let kept = projects.filter { !answered.contains($0.host ?? "") }
        projects = fresh + kept
    }

    mutating func merge(accounts fresh: AccountsData, host: String, at now: Double = Date().timeIntervalSince1970) {
        guard var rows = fresh.accounts else { return }
        if fresh.complete == false {
            for index in rows.indices {
                guard let kept = account(host: host, id: rows[index].id ?? "") else { continue }
                rows[index].keepUnread(from: kept, at: now)
            }
        }
        accounts[host] = rows
    }

    func host(_ id: String) -> LaunchHost? { hosts.first { $0.host == id } }
    func accounts(host: String, runtime: String) -> [RuntimeAccount] { (accounts[host] ?? []).filter { $0.runtime == runtime } }
    func account(host: String, id: String) -> RuntimeAccount? { (accounts[host] ?? []).first { $0.id == id } }
}

@MainActor @Observable final class LaunchCatalog {
    private struct RefreshRequest {
        var runner: any CLIRunner
        var inventory: [String]
        var inventoryIsCurrent: Bool
        var force: Bool

        var members: Set<String>? { inventoryIsCurrent ? Set(inventory) : nil }
    }

    private(set) var snapshot = LaunchSnapshot()
    private(set) var loadedAt: Date?
    private(set) var refreshing = false
    private(set) var accountsListedAt: [String: Date] = [:]
    @ObservationIgnored private(set) var requested = false
    private(set) var revision = 0
    @ObservationIgnored private let cache: URL?
    @ObservationIgnored private var restoration: Task<Void, Never>?
    @ObservationIgnored private var cacheScope: Set<String>?
    @ObservationIgnored private var usingCache = false
    @ObservationIgnored private var task: Task<Void, Never>?
    @ObservationIgnored private var pendingRefresh: RefreshRequest?
    @ObservationIgnored private var accountReads: [String: (started: Date, task: Task<Envelope, Never>)] = [:]
    @ObservationIgnored private var accountsReadAt: [String: Date] = [:]
    @ObservationIgnored private var accountsChangedAt = Date.distantPast
    @ObservationIgnored private var indexCache: (revision: Int, labels: [String: String], index: ProjectIndex)?

    init(cache: URL?, read: @escaping CacheReader = { try? Data(contentsOf: $0) }) {
        self.cache = cache
        guard let cache else { return }
        usingCache = true
        restoration = StartupCache.read({
            read(cache).flatMap { try? JSONDecoder().decode(LaunchSnapshot.self, from: $0) }
        }) { [weak self] saved in
            guard let self else { return }
            guard let saved else { cancelRestoration(); return }
            installCached(saved)
        }
    }

    func settleRestoration() async { await restoration?.value }

    func cancelRestoration() {
        guard usingCache else { return }
        restoration?.cancel()
        usingCache = false
        cacheScope = nil
    }

    func restrictCache(to ids: Set<String>) {
        guard usingCache else { return }
        cacheScope = cacheScope?.intersection(ids) ?? ids
        installCached(snapshot)
    }

    private func installCached(_ saved: LaunchSnapshot) {
        var next = saved
        if let cacheScope {
            next.restrict(to: cacheScope)
            if let last = next.last, !cacheScope.contains(last.host) { next.last = nil }
        }
        guard next != snapshot else { return }
        snapshot = next
        revision += 1
    }

    var hosts: [LaunchHost] { snapshot.hosts }
    var projects: [ProjectEntry] { snapshot.projects }

    func replace(_ next: LaunchSnapshot, persist: Bool = true) {
        cancelRestoration()
        guard next != snapshot else { return }
        let projectsChanged = next.projects != snapshot.projects
        snapshot = next
        if projectsChanged { revision += 1 }
        if persist { save() }
    }

    func remember(_ target: LaunchTarget, persist: Bool = true) {
        var next = snapshot
        next.last = target
        replace(next, persist: persist)
    }

    func index(labels: [String: String]) -> ProjectIndex {
        if let cached = indexCache, cached.revision == revision, cached.labels == labels { return cached.index }
        let index = ProjectIndex(projects: snapshot.projects, labels: labels)
        indexCache = (revision, labels, index)
        return index
    }

    func listAccounts(runner: any CLIRunner, hosts: [String]) async -> [String: Envelope] {
        let started = Date()
        var errors: [String: Envelope] = [:]
        await AccountFanout.run(["accounts", "ls"], hosts: hosts, cli: runner) { host, result in
            if !result.succeeded { errors[host] = result; return }
            if let fresh = result.data(as: AccountsData.self) { self.applyAccounts(fresh, host: host, started: started) }
        }
        return errors
    }

    private func applyAccounts(_ fresh: AccountsData, host: String, started: Date) {
        guard fresh.accounts != nil, started >= accountsListedAt[host] ?? .distantPast else { return }
        if fresh.complete != false { accountsReadAt[host] = started }
        accountsListedAt[host] = started
        var next = snapshot
        next.merge(accounts: fresh, host: host)
        replace(next)
    }

    @discardableResult
    func readAccounts(runner: any CLIRunner, host: String, since: Date, probe: Bool = false) async -> Envelope? {
        while !Task.isCancelled {
            let since = max(since, accountsChangedAt)
            if let read = accountsReadAt[host], read >= since { return nil }
            guard let running = accountReads[host] else { break }
            let result = await running.task.value
            if running.started >= since { return result }
        }
        guard !Task.isCancelled else { return nil }
        cancelRestoration()
        let started = Date()
        let read = Task { [weak self] in
            let result = await runner.run(["accounts", "ls"] + (probe ? ["--refresh"] : []), host: host, timeout: probe ? 15 : 8)
            guard let self, !Task.isCancelled else { return result }
            self.accountReads[host] = nil
            if let fresh = result.data(as: AccountsData.self) { self.applyAccounts(fresh, host: host, started: started) }
            return result
        }
        accountReads[host] = (started, read)
        return await read.value
    }

    func refresh(runner: any CLIRunner, inventory: [String], inventoryIsCurrent: Bool = true, force: Bool = false) {
        let first = RefreshRequest(runner: runner, inventory: inventory, inventoryIsCurrent: inventoryIsCurrent, force: force)
        if task != nil {
            if force { pendingRefresh = first }
            return
        }
        if let loadedAt, !force, Date().timeIntervalSince(loadedAt) < 20 { return }
        cancelRestoration()
        requested = true
        refreshing = true
        task = Task { [weak self] in
            guard let self else { return }
            var request = first
            while !Task.isCancelled {
                await self.load(request)
                guard !Task.isCancelled else { return }
                guard let next = self.pendingRefresh else { break }
                self.pendingRefresh = nil
                request = next
            }
            guard !Task.isCancelled else { return }
            self.loadedAt = Date(); self.refreshing = false; self.task = nil
        }
    }

    private func load(_ request: RefreshRequest) async {
        let since = request.force ? Date() : Date().addingTimeInterval(-20)
        let members = request.members
        if let members {
            var next = snapshot
            next.restrict(to: members)
            accountsReadAt = accountsReadAt.filter { members.contains($0.key) }
            accountsListedAt = accountsListedAt.filter { members.contains($0.key) }
            replace(next)
        }
        let known = Set(request.inventory).union(snapshot.hosts.compactMap(\.host))
        async let projects: Void = loadProjects(runner: request.runner, known: known, members: members)
        async let options: Void = loadOptions(request, since: since, members: members)
        _ = await (projects, options)
    }

    private func loadProjects(runner: any CLIRunner, known: Set<String>, members: Set<String>?) async {
        let projects = await runner.readProjects()
        guard !Task.isCancelled, let rows = projects.data?.projects else { return }
        let fresh = rows.filter { row in members.map { $0.contains(row.host ?? "") } ?? true }
        let failed = Set((projects.error?.details?["hosts"]?.object ?? [:]).keys)
        let listed = Set(fresh.compactMap(\.host))
        let all = known.union(listed)
        let answered = projects.succeeded ? all : failed.isEmpty ? listed : all.subtracting(failed)
        var next = snapshot
        next.merge(projects: fresh, answered: answered)
        replace(next)
    }

    private func loadOptions(_ request: RefreshRequest, since: Date, members: Set<String>?) async {
        let runner = request.runner
        let options = await runner.run(["launch-options", "--host", "all"], host: nil, timeout: 12)
        guard !Task.isCancelled else { return }
        let rows = (options.data(as: LaunchOptionsData.self)?.hosts ?? []).filter { row in
            guard let host = row.host else { return false }
            return members?.contains(host) ?? true
        }
        await withTaskGroup(of: Void.self) { accounts in
            if rows.isEmpty && !options.succeeded {
                if !request.inventory.isEmpty {
                    let otherHosts = self.snapshot.hosts.filter { row in !request.inventory.contains(row.host ?? "") }
                    var next = self.snapshot
                    next.merge(hosts: request.inventory.map { LaunchHost(host: $0, reachable: false) } + otherHosts)
                    self.replace(next)
                }
                await loadLegacyHosts(runner: runner, inventory: request.inventory) { row in
                    guard let host = row.host else { return }
                    var next = self.snapshot
                    var rows = next.hosts
                    if let index = rows.firstIndex(where: { $0.host == host }) { rows[index] = row }
                    else { rows.append(row) }
                    next.merge(hosts: rows)
                    self.replace(next)
                    if row.isReachable { accounts.addTask { await self.readAccounts(runner: runner, host: host, since: since) } }
                }
            } else {
                var next = self.snapshot
                let seen = Set(rows.compactMap(\.host))
                let known = members != nil ? request.inventory : options.succeeded ? [] : next.hosts.compactMap(\.host)
                let missing = known.filter { !seen.contains($0) }.map { LaunchHost(host: $0, reachable: false) }
                next.merge(hosts: rows + missing)
                self.replace(next)
                for row in next.hosts where row.isReachable {
                    if let host = row.host { accounts.addTask { await self.readAccounts(runner: runner, host: host, since: since) } }
                }
            }
        }
    }

    private func loadLegacyHosts(runner: any CLIRunner, inventory: [String], publish: (LaunchHost) -> Void) async {
        await withTaskGroup(of: LaunchHost.self) { group in
            var hosts = inventory.makeIterator()
            func enqueue() {
                guard let host = hosts.next() else { return }
                group.addTask {
                    async let models = runner.run(["models", "ls", "--all"], host: host, timeout: 12)
                    async let defaults = runner.run(["models", "defaults"], host: host, timeout: 12)
                    let (roster, chosen) = await (models, defaults)
                    return Self.legacyHost(host, roster: roster.data(as: ModelsList.self) ?? ModelsList(),
                                           defaults: chosen.data(as: ModelsDefaults.self) ?? ModelsDefaults())
                        ?? LaunchHost(host: host, reachable: false, error: roster.error)
                }
            }
            for _ in 0..<min(4, inventory.count) { enqueue() }
            while let row = await group.next(), !Task.isCancelled {
                publish(row)
                enqueue()
            }
        }
    }

    func invalidate() { stop(); loadedAt = nil; accountsChangedAt = Date() }

    func cancel() {
        stop()
        accountReads.values.forEach { $0.task.cancel() }
        accountReads = [:]
    }

    private func stop() { cancelRestoration(); task?.cancel(); task = nil; pendingRefresh = nil; refreshing = false }

    func settle() async { await task?.value }

    private func save() {
        guard let cache, let data = try? JSONEncoder().encode(snapshot) else { return }
        try? FileManager.default.createDirectory(at: cache.deletingLastPathComponent(), withIntermediateDirectories: true)
        try? data.write(to: cache, options: .atomic)
    }

    nonisolated static func legacyHost(_ host: String, roster: ModelsList, defaults: ModelsDefaults) -> LaunchHost? {
        guard let runtimes = roster.hosts?.first(where: { $0.id == host })?.runtimes, !runtimes.isEmpty else { return nil }
        let agents = runtimes.keys.sorted().map { runtime -> LaunchAgent in
            let row = runtimes[runtime]
            let chosen = defaults.row(runtime, "orchestrator")
            return LaunchAgent(runtime: runtime, account: AccountID.make(runtime: runtime, name: ""), label: RuntimeName.label(runtime),
                               installed: row?.installed, signed_in: row?.logged_in, version: row?.version,
                               default_model: chosen?.model ?? row?.default_model, default_provider: chosen?.provider, default_effort: chosen?.effort,
                               models: (row?.models ?? []).map { LaunchModel(id: $0.id, label: $0.label, provider: $0.provider, provider_name: $0.provider_name, efforts: $0.efforts, hidden: $0.hidden) })
        }
        return LaunchHost(host: host, reachable: true, agents: agents)
    }
}
