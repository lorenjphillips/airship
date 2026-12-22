import Foundation

struct LaunchOptions: Codable, Sendable {
    let hosts: [LaunchHost]
    let truncated_hosts: [String]
}

struct Projects: Codable, Sendable {
    let projects: [LaunchProject]
    let truncated_hosts: [String]
}

struct Accounts: Codable, Sendable {
    let accounts: [UsageAccount]
    let complete: Bool?
}

public struct LaunchLast: Codable, Sendable {
    public let cwd: String?
    public let runtime, account: String
    public let model, effort: String?
}

public struct LaunchProject: Codable, Sendable, Identifiable {
    public let host, path: String
    public let name, branch: String?
    public let repository: Bool?
    public let last_used: Double?
    public let uses: Int?
    public let last: LaunchLast?
    public var id: LaunchFolder { LaunchFolder(host: host, path: path) }

    static func recentFirst(_ a: Self, _ b: Self) -> Bool {
        let left = seconds(a.last_used), right = seconds(b.last_used)
        if left != right { return left > right }
        return (a.host, a.path) < (b.host, b.path)
    }
}

public struct LaunchFolder: Hashable, Sendable {
    public let host, path: String

    public init(host: String, path: String) {
        self.host = host
        self.path = path
    }
}

public struct LaunchAgent: Codable, Sendable {
    public struct Model: Codable, Sendable {
        public let id: String
        public let label, provider, provider_name, default_effort: String?
        public let efforts: [String]
        public let hidden: Bool
        public let window: Int?
    }
    public let runtime, account: String
    public let label, default_model, default_provider, default_effort: String?
    public let installed, signed_in, `default`: Bool?
    public let models: [Model]
}

public struct LaunchHost: Codable, Sendable {
    public let host: String
    let reachable: Bool
    let error: WireError?
    public let accepts: [String]?
    public let capacity: Capacity?
    public let agents: [LaunchAgent]?
    public let last: LaunchLast?
    public let roster_at: Double?
}

public struct LaunchMachine: Sendable {
    public fileprivate(set) var options: LaunchHost?
    public fileprivate(set) var projects: [LaunchProject] = []
    public fileprivate(set) var accounts: [String: UsageAccount] = [:]
    public fileprivate(set) var optionsCurrent = false
    public fileprivate(set) var projectsCurrent = false
    public fileprivate(set) var accountsCurrent = false
    var unavailableProviders = Set<String>()
    fileprivate(set) var unattended = false
    fileprivate var capacity: Capacity?

    public var freeSlots: Int {
        func free(_ row: Capacity?) -> Int {
            if let available = row?.available { return max(0, available) }
            guard let slots = row?.slots, let used = row?.used, used >= 0, slots > used else { return 0 }
            return slots - used
        }
        let slots = free(options?.capacity)
        return capacity == nil ? slots : min(slots, free(capacity))
    }

    public var isCurrent: Bool { optionsCurrent && projectsCurrent && accountsCurrent }

    var installedAgents: [LaunchAgent] {
        (options?.agents ?? []).filter { $0.installed == true && accounts[$0.account]?.runtime == $0.runtime }
    }

    func supports(_ provider: String, for agent: LaunchAgent, at now: Double) -> Bool {
        if !provider.isEmpty { return !unavailableProviders.contains(provider) }
        guard let account = accounts[agent.account] else { return false }
        return agent.signed_in != false && account.signed_in != false
            && !account.isExhausted(at: Date(timeIntervalSince1970: now))
    }

    public func usableAgents(at now: Double) -> [LaunchAgent] {
        guard isCurrent else { return [] }
        return installedAgents.filter { supports($0.default_provider ?? "", for: $0, at: now) }
    }

    public func canStart(at now: Double) -> Bool {
        guard let roles = options?.accepts, roles.contains("agent") || roles.contains("orchestrator")
        else { return false }
        return freeSlots > 0 && !usableAgents(at: now).isEmpty
    }
}

public struct LaunchCatalog: Sendable {
    public private(set) var machines: [String: LaunchMachine] = [:]
    var framework: LaunchFramework?
    var features = Set<MobileCapability>() {
        didSet {
            if !features.contains(.providers) {
                for host in machines.keys { machines[host]?.unavailableProviders = [] }
            }
        }
    }
    private(set) var active: Set<String> = []

    public var recentFolders: [LaunchFolder] {
        let projects = machines.values.flatMap(\.projects).filter { seconds($0.last_used) > 0 }
        var folders = projects.sorted(by: LaunchProject.recentFirst).map(\.id)
        var seen = Set(folders)
        for host in machines.keys.sorted() {
            guard let path = machines[host]?.options?.last?.cwd, !path.isEmpty else { continue }
            let folder = LaunchFolder(host: host, path: path)
            if seen.insert(folder).inserted { folders.append(folder) }
        }
        return folders
    }

    func suggestedHost(at now: Double) -> String? {
        let ordered = machines.keys.sorted()
        let ready = ordered.filter { machines[$0]?.canStart(at: now) == true }
        let recent = ready.compactMap { machines[$0]?.projects.first }.filter { seconds($0.last_used) > 0 }
        return recent.min(by: LaunchProject.recentFirst)?.host ?? ready.first ?? ordered.first
    }

    @discardableResult
    mutating func sync(_ directory: SessionDirectory, enabled: Bool) -> Bool {
        var next: [String: LaunchMachine] = [:]
        var eligible = Set<String>()
        var changed = false
        for section in directory.sections {
            guard case .host(let id) = section.id, validHost(id) else { continue }
            if machines[id] == nil || machines[id]?.capacity != section.host.capacity { changed = true }
            var machine = machines[id] ?? LaunchMachine()
            let unattended = section.host.permissions?.mode == "unattended"
            if machine.unattended != unattended { changed = true }
            machine.unattended = unattended
            machine.capacity = section.host.capacity
            if enabled && section.host.acceptsWrites && (section.host.stale_s ?? 0) == 0 {
                eligible.insert(id)
            } else {
                machine.optionsCurrent = false
                machine.projectsCurrent = false
                machine.accountsCurrent = false
            }
            next[id] = machine
        }
        guard changed || next.count != machines.count || eligible != active else { return false }
        active = eligible
        machines = next
        return true
    }

    mutating func merge(_ result: ReadResult<LaunchOptions>?) {
        let rows = Dictionary(grouping: result?.value.hosts ?? [], by: \.host)
        let answered = answeredHosts(result, truncated: result?.value.truncated_hosts)
        for id in active {
            guard answered.contains(id), let items = rows[id], items.count == 1, let row = items.first,
                  row.reachable, row.error == nil, let agents = row.agents, row.capacity != nil,
                  Set(agents.map(\.account)).count == agents.count else {
                machines[id]?.optionsCurrent = false
                continue
            }
            machines[id]?.options = row
            machines[id]?.optionsCurrent = true
        }
    }

    mutating func merge(_ result: ReadResult<Projects>?) {
        let rows = Dictionary(grouping: result?.value.projects ?? [], by: \.host)
        let answered = answeredHosts(result, truncated: result?.value.truncated_hosts)
        for id in active {
            machines[id]?.projectsCurrent = answered.contains(id)
            guard answered.contains(id) || machines[id]?.projects.isEmpty == true else { continue }
            var seen = Set<String>()
            machines[id]?.projects = (rows[id] ?? []).sorted(by: LaunchProject.recentFirst)
                .filter { !$0.path.isEmpty && seen.insert($0.path).inserted }
        }
    }

    mutating func merge(_ result: ReadResult<Accounts>?, on host: String, providers: ReadResult<ReportData>? = nil,
                        at now: Double = Date().timeIntervalSince1970) {
        guard active.contains(host) else { return }
        let reported = providers?.partial == nil ? providers?.value.providers ?? [] : []
        machines[host]?.unavailableProviders = Set(reported.filter { $0.key_present == false }.map(\.id))
        guard let result, result.partial == nil else { machines[host]?.accountsCurrent = false; return }
        let accounts = Dictionary(grouping: result.value.accounts, by: \.id)
        let incomplete = result.value.complete == false
        let cached = incomplete ? machines[host]?.accounts ?? [:] : [:]
        machines[host]?.accounts = accounts.compactMapValues { rows in
            guard rows.count == 1, let row = rows.first else { return nil }
            return cached[row.id].map { row.keepingUnread(from: $0, at: now) } ?? row
        }
        machines[host]?.accountsCurrent = !incomplete
    }

    private func answeredHosts<T>(_ result: ReadResult<T>?, truncated: [String]?) -> Set<String> {
        guard let result, let truncated else { return [] }
        let complete = active.subtracting(truncated)
        guard let partial = result.partial else { return complete }
        guard let failed = partial.details?.hosts, !failed.isEmpty else { return [] }
        return complete.subtracting(failed.keys)
    }
}

func seconds(_ timestamp: Double?) -> Double {
    guard let value = timestamp, value.isFinite, value > 0 else { return 0 }
    return value > 100_000_000_000 ? value / 1000 : value
}
