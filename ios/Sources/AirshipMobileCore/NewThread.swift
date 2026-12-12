import Foundation

public struct RecentArchive: Codable, Equatable, Sendable {
    public let id: String
    public let host, name, title, session_id, role, cwd, moved_to: String?
    public let started, closed: Double?
    public let resumable, delivery_unsettled: Bool?
}

public struct RecentSession: Identifiable, Sendable {
    public enum ID: Hashable, Sendable {
        case live(UnitReference)
        case archive(host: String, id: String)
    }

    public let id: ID
    public let host, title: String
    public let path: String?
    public let time: Double
    private let session: String?
    private let key: String

    private static func newest(_ a: Self, _ b: Self) -> Bool {
        a.time != b.time ? a.time > b.time : (a.host, a.key) < (b.host, b.key)
    }

    public static func suggestions(in directory: SessionDirectory, limit: Int = 5, liveOn machine: String? = nil) -> [Self] {
        var rows: [Self] = []
        for section in directory.sections {
            guard case .host(let host) = section.id, validHost(host), machine == nil || machine == host else { continue }
            let live = section.sessions.compactMap { item -> Self? in
                let unit = item.unit
                guard !unit.programmatic, unit.readOnlyReason == nil else { return nil }
                return Self(id: .live(item.id), host: host, title: unit.visibleTitle, path: unit.dir,
                            time: max(seconds(unit.since), seconds(unit.started)), session: unit.session_id, key: item.id.id)
            }
            var seen = Set<String>()
            for row in live.sorted(by: newest) {
                if let session = row.session, !session.isEmpty, !seen.insert(session).inserted { continue }
                rows.append(row)
            }
            if machine != nil { continue }
            seen.formUnion((section.host.units ?? []).compactMap(\.session_id))
            let closed = (section.host.history ?? []).compactMap { archive -> Self? in
                guard archive.host == nil || archive.host == host, !archive.id.isEmpty, archive.moved_to == nil,
                      archive.role != "lane", archive.resumable != false, let session = archive.session_id,
                      !session.isEmpty else { return nil }
                return Self(id: .archive(host: host, id: archive.id), host: host,
                            title: archive.title ?? archive.name ?? archive.id, path: archive.cwd,
                            time: max(seconds(archive.started), seconds(archive.closed)), session: session, key: archive.id)
            }
            var archives = Set<String>()
            for row in closed.sorted(by: newest) {
                guard let session = row.session, !seen.contains(session), archives.insert(row.key).inserted else { continue }
                seen.insert(session)
                rows.append(row)
            }
        }
        return Array(rows.sorted(by: newest).prefix(max(0, limit)))
    }
}

public struct NewThreadDraft: Sendable {
    public enum Edit: Sendable {
        case role(String), tier(String), runtime(String), model(ThreadModel), custom(String), provider(String), effort(String)
        case host(String), folder(LaunchFolder), account(String), worktree(Bool), prompt(String)
    }

    public private(set) var host: String?
    public private(set) var path: String?
    public private(set) var account: String?
    public private(set) var choices = LaunchChoices()
    public private(set) var worktree = false
    public private(set) var prompt = ""
    public private(set) var pristine = true

    public init(host: String? = nil) { self.host = host }

    public init(inheriting target: UnitReference, in directory: SessionDirectory) {
        host = target.host
        guard let unit = directory.unit(target), let dir = unit.dir, !dir.isEmpty,
              !dir.contains("/.airship/worktrees/"), unit.role != "lane", unit.owns_worktree != true else { return }
        path = dir
    }

    public mutating func edit(_ edit: Edit, in catalog: LaunchCatalog, at now: Double) {
        pristine = false
        switch edit {
        case .host(let next):
            if next != (host ?? catalog.suggestedHost(at: now)) {
                path = nil; account = nil; choices = LaunchChoices(); worktree = false
            }
            host = next
        case .folder(let folder):
            if folder.host != (host ?? catalog.suggestedHost(at: now)) { account = nil; choices = LaunchChoices() }
            if worktree && resolve(in: catalog, at: now)?.folder != folder { worktree = false }
            host = folder.host
            path = folder.path
        case .account(let id): account = id.isEmpty ? nil : id
        case .role(let role): choices.role = role
        case .tier(let tier): choices.tier = tier
        case .runtime(let runtime):
            account = nil
            choices = LaunchChoices(role: choices.role, tier: choices.tier, runtime: runtime)
        case .model(let model): choices.model = model
        case .custom(let text): choices.custom = text
        case .provider(let provider): choices.provider = provider
        case .effort(let effort): choices.effort = effort
        case .worktree(let enabled): worktree = enabled
        case .prompt(let text): prompt = text
        }
        switch edit {
        case .role, .tier, .model, .account, .custom, .provider:
            if !choices.effort.isEmpty, resolve(in: catalog, at: now)?.picker.efforts.contains(choices.effort) != true {
                choices.effort = ""
            }
        default: break
        }
    }

    public struct Selection: Sendable {
        public let folder: LaunchFolder
        public let agent: LaunchAgent?
        public let previous: LaunchLast?
        public let picker: LaunchPicker
        public let canStart: Bool
    }

    public func resolve(in catalog: LaunchCatalog, at now: Double) -> Selection? {
        let machines = catalog.machines
        guard let host = host ?? catalog.suggestedHost(at: now) else { return nil }
        let machine = machines[host]
        let last = machine?.options?.last
        let recentPath = machine?.projects.first { seconds($0.last_used) > 0 }?.path
        let cwd = path ?? last?.cwd.flatMap { $0.isEmpty ? nil : $0 } ?? recentPath ?? "~"
        let folder = LaunchFolder(host: host, path: cwd)
        let project = machine?.projects.first { $0.id == folder }?.last
        let prior = last?.cwd == cwd ? last : project ?? last
        let picker = LaunchPicker(self, machine: machine ?? LaunchMachine(), catalog: catalog, now: now)
        let agent: LaunchAgent?
        if account != nil || !choices.runtime.isEmpty {
            agent = picker.agent
        } else {
            let usable = machine?.usableAgents(at: now) ?? []
            let matching = usable.filter { $0.runtime == prior?.runtime }
            let remembered = matching.first { $0.account == prior?.account }
            let preferred = matching.first { $0.default == true } ?? matching.first
            let fallback = usable.first { $0.default == true } ?? usable.first
            agent = remembered ?? preferred ?? fallback
        }
        let previous = prior?.account == agent?.account && prior?.runtime == agent?.runtime ? prior : nil
        return Selection(folder: folder, agent: agent, previous: previous, picker: picker,
                         canStart: folder.validPath && picker.filters != nil && (machine?.freeSlots ?? 0) > 0)
    }
}
