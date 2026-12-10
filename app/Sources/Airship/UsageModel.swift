import Foundation
import Observation

enum UsageFormat {
    static func span(_ seconds: Double) -> String {
        let minutes = Int(max(0, seconds) / 60)
        if minutes < 1 { return "under 1m" }
        let days = minutes / 1440, hours = minutes % 1440 / 60, rest = minutes % 60
        if days > 0 { return hours > 0 ? "\(days)d \(hours)h" : "\(days)d" }
        if hours > 0 { return rest > 0 ? "\(hours)h \(rest)m" : "\(hours)h" }
        return "\(rest)m"
    }

    static func window(minutes: Double?, id: String?) -> String {
        if let minutes, minutes > 0 {
            let whole = Int(minutes)
            switch whole {
            case 10080: return "Weekly"
            case 1440: return "Daily"
            case _ where whole % 1440 == 0: return "\(whole / 1440)-day"
            case _ where whole % 60 == 0: return "\(whole / 60)-hour"
            default: return "\(whole)-minute"
            }
        }
        guard let id, !id.isEmpty else { return "Limit" }
        guard let unit = id.last, let count = Int(id.dropLast()), count > 0 else { return id }
        switch unit {
        case "d": return count == 7 ? "Weekly" : count == 1 ? "Daily" : "\(count)-day"
        case "h": return "\(count)-hour"
        case "m": return "\(count)-minute"
        default: return id
        }
    }

    static func plan(_ plan: String?) -> String? {
        guard let plan, !plan.isEmpty else { return nil }
        return plan.first?.isLowercase == true ? plan.prefix(1).uppercased() + plan.dropFirst() : plan
    }
}

struct PlanWindow: Equatable, Identifiable {
    enum Phase: Equatable { case current, stale, reset, unknown }
    static let freshFor: Double = 900

    var id: String
    var label: String
    var used: Double?
    var resetsAt: Double?
    var observedAt: Double?
    var state: String?

    init(_ window: AccountWindow, index: Int) {
        id = "\(index)|" + (window.id ?? "")
        label = UsageFormat.window(minutes: window.window_minutes, id: window.id)
        used = window.used_percent; resetsAt = window.resets_at; observedAt = window.observed_at; state = window.state
    }

    init(_ window: UsageWindow, index: Int) {
        id = "\(index)|" + (window.id ?? "")
        label = UsageFormat.window(minutes: window.window_minutes, id: nil)
        used = window.used_percent ?? window.reported_used_percent
        resetsAt = window.resets_at; observedAt = window.observed_at; state = window.state ?? window.freshness
    }

    func phase(at now: Double) -> Phase {
        if state == "reset_passed" || resetsAt.map({ $0 <= now }) == true { return .reset }
        guard let used, used.isFinite, (0...100).contains(used) else { return .unknown }
        if let observedAt { return now - observedAt > Self.freshFor || observedAt > now + 60 ? .stale : .current }
        return state == "stale" ? .stale : .current
    }

    func percent(at now: Double) -> Double? {
        switch phase(at: now) {
        case .current, .stale: return used
        case .reset: return 0
        case .unknown: return nil
        }
    }

    func detail(at now: Double) -> String {
        let phase = phase(at: now)
        var parts: [String] = []
        switch phase {
        case .reset: parts.append("window reset")
        case .unknown: parts.append("no reading yet")
        case .current, .stale:
            if let resetsAt { parts.append("resets in " + UsageFormat.span(resetsAt - now)) }
        }
        if phase == .stale || phase == .reset {
            if let observedAt, observedAt <= now { parts.append("read " + UsageFormat.span(now - observedAt) + " ago") }
            else if phase == .stale { parts.append("old reading") }
        }
        return parts.joined(separator: " · ")
    }
}

struct PlanAccount: Equatable, Identifiable {
    enum Note: Equatable { case signedOut, unreachable, exhausted, noReading, stale }

    var id: String
    var host: String
    var runtime: String
    var name: String
    var plan: String?
    var email: String?
    var signedIn: Bool?
    var reachable = true
    var exhaustedUntil: Double?
    var windows: [PlanWindow]

    func peak(at now: Double) -> Double? { windows.compactMap { $0.percent(at: now) }.max() }

    func note(at now: Double) -> Note? {
        if signedIn == false { return .signedOut }
        if !reachable { return .unreachable }
        if exhaustedUntil.map({ $0 > now }) == true { return .exhausted }
        if windows.allSatisfy({ $0.phase(at: now) == .unknown }) { return .noReading }
        if windows.contains(where: { $0.phase(at: now) == .stale }) { return .stale }
        return nil
    }

    func hint(at now: Double, machine: String) -> String? {
        switch note(at: now) {
        case .signedOut: return "Signed out. Sign in under Settings, Accounts to read its limits."
        case .unreachable: return machine + " is not answering, so this is its last reading. Check the machine under Settings, Hosts."
        case .exhausted: return "Limit reached. Threads on this account wait until it " + (exhaustedUntil.map { "resets in " + UsageFormat.span($0 - now) } ?? "resets") + "."
        case .noReading: return "No limit reading yet. It appears after the first reply in a thread on this account."
        case .stale: return "Old reading. It updates the next time a thread on this account replies."
        case nil: return nil
        }
    }
}

enum UsageSummary {
    static func accounts(_ snapshot: LaunchSnapshot, hosts: [String], unreachable: Set<String> = []) -> [PlanAccount] {
        let order = ["claude", "codex"]
        func rank(_ row: RuntimeAccount) -> Int { order.firstIndex(of: row.runtime ?? "") ?? order.count }
        var listed = hosts
        for host in snapshot.accounts.keys.sorted() where !listed.contains(host) { listed.append(host) }
        return listed.flatMap { host -> [PlanAccount] in
            let reachable = !unreachable.contains(host) && snapshot.host(host)?.isReachable != false
            let rows = (snapshot.accounts[host] ?? []).enumerated().sorted { a, b in
                if rank(a.element) != rank(b.element) { return rank(a.element) < rank(b.element) }
                if (a.element.default == true) != (b.element.default == true) { return a.element.default == true }
                return a.offset < b.offset
            }
            return rows.map { _, row in
                PlanAccount(id: host + "|" + (row.id ?? row.displayName), host: host, runtime: row.runtime ?? AccountID.runtime(row.id ?? "") ?? "", name: row.displayName,
                            plan: UsageFormat.plan(row.plan), email: row.email, signedIn: row.signed_in, reachable: reachable, exhaustedUntil: row.exhausted_until,
                            windows: (row.windows ?? []).enumerated().map { PlanWindow($1, index: $0) })
            }
        }
    }

    static func accounts(_ usage: [HostUsage]) -> [PlanAccount] {
        usage.flatMap { host in
            (host.accounts ?? []).enumerated().map { index, row in
                PlanAccount(id: (host.id ?? "") + "|\(index)", host: host.id ?? "", runtime: row.runtime ?? "", name: row.account ?? "default", plan: UsageFormat.plan(row.plan),
                            windows: (row.windows ?? []).enumerated().map { PlanWindow($1, index: $0) })
            }
        }
    }

    static func peak(_ accounts: [PlanAccount], at now: Double) -> Double? {
        accounts.filter { $0.signedIn != false }.compactMap { $0.peak(at: now) }.max()
    }

    static func title(_ accounts: [PlanAccount], at now: Double) -> String {
        guard let peak = peak(accounts, at: now) else { return "Usage" }
        let title = "Usage · \(Int(peak.rounded()))%"
        let top = accounts.filter { $0.signedIn != false }.flatMap(\.windows).filter { $0.percent(at: now) == peak }
        guard top.allSatisfy({ $0.phase(at: now) == .stale }) else { return title }
        let read = top.compactMap(\.observedAt).filter { $0 <= now }.max()
        return title + " · " + (read.map { UsageFormat.span(now - $0).prefix { $0 != " " } + " ago" } ?? "old")
    }

    static func nearLimit(_ accounts: [PlanAccount], at now: Double) -> Bool {
        accounts.contains { $0.signedIn != false && ($0.note(at: now) == .exhausted || ($0.peak(at: now) ?? 0) >= 90) }
    }
}

struct UsagePulse: Equatable {
    var working: Set<String> = []
    var limited: Set<String> = []

    init(_ status: HostStatus?) {
        for unit in status?.units ?? [] {
            let key = unit.id ?? unit.displayName
            if unit.activity == "working" { working.insert(key) }
            if unit.blocked?.kind == "limit" { limited.insert(key) }
        }
    }

    func moved(from old: UsagePulse) -> Bool { !old.working.isSubset(of: working) || !limited.isSubset(of: old.limited) }
}

@MainActor @Observable final class UsageBoard {
    let floor: TimeInterval
    private(set) var reading: Set<String> = []
    private(set) var failures: [String: Envelope] = [:]
    private(set) var machines: [String: HostUsage] = [:]
    private(set) var machineReading: Set<String> = []
    private(set) var machineFailures: [String: Envelope] = [:]
    @ObservationIgnored private var readAt: [String: Date] = [:]
    @ObservationIgnored private var tasks: [String: Task<Void, Never>] = [:]
    @ObservationIgnored private var later: [String: Task<Void, Never>] = [:]

    init(floor: TimeInterval = 30) { self.floor = floor }

    func readAccounts(runner: any CLIRunner, catalog: LaunchCatalog, hosts: [String], force: Bool = false, follow: Bool = false) {
        for host in hosts {
            let key = "accounts|" + host
            guard begin(key, force: force) else {
                if follow, later[key] == nil {
                    let seen = readAt[key]
                    let wait = max(0, floor - Date().timeIntervalSince(seen ?? .distantPast))
                    later[key] = Task { [weak self] in
                        try? await Task.sleep(for: .seconds(wait))
                        await self?.tasks[key]?.value
                        guard let self, !Task.isCancelled else { return }
                        self.later[key] = nil
                        if self.readAt[key] == seen { self.readAccounts(runner: runner, catalog: catalog, hosts: [host], force: true) }
                    }
                }
                continue
            }
            reading.insert(host)
            tasks[key] = Task { [weak self] in
                let result = await runner.run(["accounts", "ls"], host: host, timeout: 8)
                guard let self, !Task.isCancelled else { return }
                self.reading.remove(host)
                self.tasks["accounts|" + host] = nil
                if let rows = result.data(as: AccountsData.self)?.accounts {
                    var next = catalog.snapshot
                    next.accounts[host] = rows
                    catalog.replace(next)
                    self.failures[host] = nil
                } else { self.failures[host] = result }
            }
        }
    }

    func readMachines(runner: any CLIRunner, hosts: [String], force: Bool = false) {
        for host in hosts where begin("usage|" + host, force: force) {
            machineReading.insert(host)
            tasks["usage|" + host] = Task { [weak self] in
                let result = await runner.run(["usage"], host: host, timeout: 12)
                guard let self, !Task.isCancelled else { return }
                self.machineReading.remove(host)
                self.tasks["usage|" + host] = nil
                if let usage = result.data(as: UsageData.self)?.hosts?.first {
                    self.machines[host] = usage
                    self.machineFailures[host] = nil
                } else { self.machineFailures[host] = result }
            }
        }
    }

    func settle() async { while let task = later.values.first ?? tasks.values.first { await task.value } }

    func cancel() {
        (Array(tasks.values) + Array(later.values)).forEach { $0.cancel() }
        tasks = [:]; later = [:]; reading = []; machineReading = []
    }

    private func begin(_ key: String, force: Bool) -> Bool {
        guard tasks[key] == nil else { return false }
        if !force, let last = readAt[key], Date().timeIntervalSince(last) < floor { return false }
        readAt[key] = Date()
        return true
    }
}
