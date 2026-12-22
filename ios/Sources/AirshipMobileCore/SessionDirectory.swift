import Foundation

public struct SessionDirectory: Sendable {
    public let hosts: [HostStatus]
    public let sections: [SessionSection]
    public let blocked: [SessionItem]
    private let units: [UnitReference: UnitStatus]
    private let aliases: [String: UnitReference]
    private let inventory: [String: HostStatus]

    init(_ hosts: [HostStatus] = []) {
        self.hosts = hosts
        let groups = Dictionary(grouping: hosts, by: \.id)
        let sections = hosts.enumerated().map { index, host in
            SessionSection(host: host, index: index, unique: groups[host.id]?.count == 1)
        }
        self.sections = sections
        let rows = sections.flatMap { $0.sessions + $0.lanes }
        blocked = rows.filter { $0.unit.blocked != nil || $0.unit.activity == "needs_you" }
        units = Dictionary(uniqueKeysWithValues: rows.map { ($0.id, $0.unit) })
        var aliases: [String: UnitReference] = [:]
        for row in rows {
            aliases[row.id.id] = row.id
            aliases["\(row.id.host):\(row.id.unit)"] = row.id
        }
        self.aliases = aliases
        inventory = Dictionary(uniqueKeysWithValues: sections.compactMap {
            guard case .host(let id) = $0.id else { return nil }
            return (id, $0.host)
        })
    }

    public func host(_ id: String) -> HostStatus? { inventory[id] }
    public func unit(_ target: UnitReference) -> UnitStatus? { units[target] }
    func session(named name: String, on host: String) -> UnitReference? {
        let key = name.hasPrefix(host + ":") ? name : "\(host):\(name)"
        guard let ref = aliases[key], ref.host == host else { return nil }
        return ref
    }

    func orchestrator(of target: UnitReference) -> UnitReference? {
        var seen: Set<UnitReference> = [target], cursor = target
        while let next = owner(of: cursor), seen.insert(next).inserted {
            if units[next]?.role == "orchestrator" { return next }
            cursor = next
        }
        return nil
    }

    private func owner(of target: UnitReference) -> UnitReference? {
        guard let unit = units[target], let raw = unit.owner ?? unit.parent, raw != "operator" else { return nil }
        let parts = raw.split(separator: ":", maxSplits: 1).map(String.init)
        guard let name = parts.last else { return nil }
        let matches = units.filter { $0.key.unitID == name }.sorted { $0.key.host < $1.key.host }
        return (matches.first { $0.value.phase != "stopped" } ?? matches.first)?.key
            ?? session(named: name, on: parts.count == 2 ? parts[0] : target.host)
    }
}

public struct SessionItem: Identifiable, Sendable {
    public let id: UnitReference
    public let unit: UnitStatus
    public let depth: Int
    public let childCount: Int
    fileprivate let parent: UnitReference?
}

private extension UnitStatus {
    func matches(_ query: String) -> Bool {
        [visibleTitle, displayName, roleLabel, runtime, summary]
            .contains { $0?.localizedCaseInsensitiveContains(query) == true }
    }
}

public struct SessionSection: Identifiable, Sendable {
    public enum ID: Hashable, Sendable {
        case host(String), unavailable(Int)
    }

    public let id: ID
    public let host: HostStatus
    public private(set) var sessions: [SessionItem]
    public private(set) var lanes: [SessionItem]
    public private(set) var unavailable: [UnitStatus]

    fileprivate init(host: HostStatus, index: Int, unique: Bool) {
        self.host = host
        let units = host.units ?? []
        guard unique, let hostID = host.id else {
            id = .unavailable(index)
            unavailable = units
            sessions = []
            lanes = []
            return
        }
        id = .host(hostID)
        let tree = SessionTree(host: hostID, units: units)
        sessions = tree.rows(lanes: false)
        lanes = tree.rows(lanes: true)
        unavailable = tree.unavailable
    }

    fileprivate func matching(_ query: String) -> Self? {
        guard !query.isEmpty, !host.displayName.localizedCaseInsensitiveContains(query),
              host.id?.localizedCaseInsensitiveContains(query) != true else { return self }
        func matches(_ items: [SessionItem]) -> [SessionItem] {
            var visible = Set<UnitReference>()
            for item in items.reversed() where visible.contains(item.id) || item.unit.matches(query) {
                visible.insert(item.id)
                if let parent = item.parent { visible.insert(parent) }
            }
            return items.filter { visible.contains($0.id) }
        }
        var result = self
        result.sessions = matches(sessions)
        result.lanes = matches(lanes)
        result.unavailable = unavailable.filter { $0.matches(query) }
        return result.sessions.isEmpty && result.lanes.isEmpty && result.unavailable.isEmpty ? nil : result
    }
}

public struct SessionListState: Sendable {
    public enum Group: Hashable, Sendable {
        case session(UnitReference), lanes(SessionSection.ID)
    }

    public var query = ""
    private var collapsed = Set<Group>()
    private var filter: String { query.trimmingCharacters(in: .whitespacesAndNewlines) }
    public var isFiltering: Bool { !filter.isEmpty }

    public init() {}

    public func sections(in directory: SessionDirectory) -> [SessionSection] {
        let text = filter
        return directory.sections.compactMap { $0.matching(text) }
    }

    public func expanded(_ group: Group) -> Bool { isFiltering || !collapsed.contains(group) }

    public mutating func toggle(_ group: Group) {
        guard !isFiltering else { return }
        if !collapsed.insert(group).inserted { collapsed.remove(group) }
    }

    public mutating func revealLane(_ target: UnitReference) {
        query = ""
        collapsed.remove(.lanes(.host(target.host)))
    }

    public mutating func reveal(_ target: UnitReference, in directory: SessionDirectory) {
        query = ""
        guard let section = directory.sections.first(where: { $0.id == .host(target.host) }) else { return }
        let inLanes = section.lanes.contains { $0.id == target }
        if inLanes { collapsed.remove(.lanes(section.id)) }
        var next = target
        for item in (inLanes ? section.lanes : section.sessions).reversed() where item.id == next {
            guard let parent = item.parent else { break }
            collapsed.remove(.session(parent))
            next = parent
        }
    }

    public mutating func reconcile(with directory: SessionDirectory) {
        collapsed = collapsed.filter { group in
            switch group {
            case .session(let target): directory.unit(target) != nil
            case .lanes(let id): directory.sections.contains { $0.id == id }
            }
        }
    }

    public func visible(_ items: [SessionItem]) -> [SessionItem] {
        guard !isFiltering, !collapsed.isEmpty else { return items }
        var hiddenBelow = Int.max
        return items.filter { row in
            guard row.depth <= hiddenBelow else { return false }
            hiddenBelow = collapsed.contains(.session(row.id)) ? row.depth : Int.max
            return true
        }
    }
}

private struct SessionTree {
    let unavailable: [UnitStatus]
    private let units: [UnitStatus]
    private let references: [UnitReference?]
    private let roots: [Int]
    private let children: [Int: [Int]]

    init(host: String, units: [UnitStatus]) {
        self.units = units
        let refs = units.map { $0.reference(on: host) }
        references = refs
        var aliases: [String: [Int]] = [:]
        for (index, ref) in refs.enumerated() {
            guard let ref else { continue }
            aliases[ref.unit, default: []].append(index)
            if let id = ref.unitID, id != ref.unit { aliases[id, default: []].append(index) }
        }
        let valid = units.indices.filter { index in
            guard let ref = refs[index] else { return false }
            return aliases[ref.unit]?.count == 1 && aliases[ref.unitID ?? ref.unit]?.count == 1
        }
        let accepted = Set(valid)
        unavailable = units.indices.filter { !accepted.contains($0) }.map { units[$0] }
        let ranks = ["orchestrator": 0, "lane": 1, "agent": 2]
        func order(_ index: Int) -> (Int, String, String) {
            let unit = units[index]
            return (ranks[unit.role ?? "agent", default: 3], unit.visibleTitle, unit.displayName)
        }
        let ordered = valid.sorted { order($0) < order($1) }
        var parents: [Int: Int] = [:]
        for index in ordered where units[index].role != "orchestrator" {
            guard let raw = units[index].parent else { continue }
            let local = raw.hasPrefix(host + ":") ? String(raw.dropFirst(host.count + 1)) : raw
            if let parent = aliases[local]?.first, accepted.contains(parent), parent != index {
                parents[index] = parent
            }
        }
        var owned: [Int: Bool] = [:]
        for index in ordered where owned[index] == nil {
            var path = Set<Int>()
            var cursor = index
            while owned[cursor] == nil, let parent = parents[cursor] {
                guard path.insert(cursor).inserted else {
                    for member in path { parents[member] = nil }
                    break
                }
                cursor = parent
            }
            let hasOrchestrator = owned[cursor] ?? (units[cursor].role == "orchestrator")
            owned[cursor] = hasOrchestrator
            for member in path { owned[member] = hasOrchestrator }
        }
        var nested: [Int: [Int]] = [:]
        var roots: [Int] = []
        for index in ordered {
            if let parent = parents[index], units[index].role != "lane" || owned[index] == true {
                nested[parent, default: []].append(index)
            } else {
                roots.append(index)
            }
        }
        self.roots = roots
        children = nested
    }

    func rows(lanes: Bool) -> [SessionItem] {
        var result: [SessionItem] = []
        var stack: [(Int, Int, UnitReference?)] = roots.reversed().compactMap { index in
            (units[index].role == "lane") == lanes ? (index, 0, nil) : nil
        }
        while let (index, depth, parent) = stack.popLast() {
            guard let ref = references[index] else { continue }
            let nested = children[index] ?? []
            result.append(SessionItem(id: ref, unit: units[index], depth: depth, childCount: nested.count, parent: parent))
            for child in nested.reversed() { stack.append((child, depth + 1, ref)) }
        }
        return result
    }
}
