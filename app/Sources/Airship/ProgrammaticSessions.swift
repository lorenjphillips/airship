import Foundation

extension Unit {
    var isCommand: Bool { [kind, process_kind].contains("command") || (roleName == "lane" && runtime?.isEmpty != false) }
    var isFinished: Bool { ["done", "failed", "stopped"].contains(activity ?? "") || result?.object?.isEmpty == false }
    var isLane: Bool { caps?.oneshot ?? (roleName == "lane") }
    var isMoving: Bool { activity == "moving" || move.map { !["done", "rolled_back"].contains($0.state ?? "active") } == true }
    var isSettledLane: Bool {
        guard roleName == "lane", !isMoving else { return false }
        guard let phase else { return isFinished }
        return ["stopped", "closed"].contains(phase) || ["done", "failed"].contains(activity ?? "")
    }
    var ownerID: String? {
        guard let owner, !owner.isEmpty, owner != "operator" else { return nil }
        return owner.split(separator: ":", maxSplits: 1).last.map(String.init)
    }
    var isTypeable: Bool { !isLane && !isCommand && (!isFinished || isMoving) }
}

enum ComposerAction: String, CaseIterable, Identifiable {
    case messageOrchestrator = "Message Orchestrator", restart = "Restart", retry = "Retry", openTerminal = "Open Terminal"
    var id: String { rawValue }
}

enum ComposerState: Equatable {
    case ready, missing, lane, command, finished, stopped, connecting, offline, moving

    init(_ unit: Unit?, reachable: Bool, connecting: Bool = false) {
        guard let unit else { self = connecting ? .connecting : .missing; return }
        if unit.isCommand || unit.isLane { self = unit.isFinished ? .finished : unit.isCommand ? .command : .lane }
        else if !unit.isTypeable { self = .stopped }
        else { self = connecting ? .connecting : !reachable ? .offline : unit.isMoving ? .moving : .ready }
    }

    func message(host: String, destination: String) -> String? {
        switch self {
        case .ready: return nil
        case .missing: return "This session is not listed on \(host). Retry to check again."
        case .lane: return "Lane running. It works from its brief and can't receive messages."
        case .command: return "Command running. There is no agent to message."
        case .finished: return "Finished. This run can't receive messages."
        case .stopped: return "Session stopped. Restart it to send a message."
        case .connecting: return "Connecting to \(host). You can send when it connects."
        case .offline: return "Can't reach \(host). Your draft is kept."
        case .moving: return "Moving to \(destination). You can send when the move finishes."
        }
    }

    func actions(orchestrator: Bool) -> [ComposerAction] {
        switch self {
        case .ready: return []
        case .missing: return [.retry, .openTerminal]
        case .lane, .finished: return orchestrator ? [.messageOrchestrator, .openTerminal] : [.openTerminal]
        case .command, .connecting, .moving: return [.openTerminal]
        case .stopped: return [.restart, .openTerminal]
        case .offline: return [.retry]
        }
    }
}

struct HostedUnit: Equatable, Identifiable {
    let host: String
    let unit: Unit
    var key: String { host + ":" + unit.displayName }
    var id: String { key }
    static func lanesKey(_ host: String) -> String { host + ":@lanes" }
}

struct LaneRoll: Equatable {
    private(set) var homes: [String: String] = [:]
    private(set) var visiting: [String: [HostedUnit]] = [:]
    private(set) var omitted: [String: Int] = [:]

    init(_ hosts: [(String, HostStatus?)] = []) {
        var owners: [String: HostedUnit] = [:]
        for (host, status) in hosts {
            for unit in status?.units ?? [] {
                if let id = unit.unit_id, owners[id]?.unit.isAlive != true { owners[id] = HostedUnit(host: host, unit: unit) }
            }
        }
        func orchestrator(_ owner: String?) -> HostedUnit? {
            var cursor = owner, seen = Set<String>()
            while let id = cursor, seen.insert(id).inserted, let found = owners[id] {
                if found.unit.roleName == "orchestrator" { return found }
                cursor = found.unit.ownerID
            }
            return nil
        }
        for (host, status) in hosts {
            let lanes = (status?.units ?? []).filter { $0.roleName == "lane" }
            for lane in lanes {
                guard let home = orchestrator(lane.ownerID)?.host, home != host else { continue }
                let row = HostedUnit(host: host, unit: lane)
                homes[row.key] = home
                visiting[home, default: []].append(row)
            }
            for row in status?.stopped ?? [] where row.role == "lane" {
                let listed = lanes.filter { $0.isSettledLane && $0.owner == row.owner }.count
                let extra = (row.count ?? 0) - listed
                guard extra > 0 else { continue }
                let owner = orchestrator(Unit(owner: row.owner).ownerID)
                omitted[owner?.key ?? HostedUnit.lanesKey(host), default: 0] += extra
            }
        }
    }
}

struct LaneSummary: Equatable {
    var running = 0
    var finished: [HostedUnit] = []
    var omitted = 0
    var total: Int { running + finished.count + omitted }
    var label: String { "\(total) \(total == 1 ? "lane" : "lanes")" }
    var detail: String { "\(running) running · \(finished.count + omitted) finished" }
}

struct SessionTree {
    struct Row {
        var host: String
        var unit: Unit
        var depth: Int
        var childCount: Int
        var inLanesGroup = false
        var lanes = LaneSummary()
        var key: String { host + ":" + unit.displayName }
    }
    let host: String
    let units: [HostedUnit]
    private let parents: [String: String]
    private let summaries: [String: LaneSummary]

    init(units local: [Unit], host: String, roll: LaneRoll = LaneRoll()) {
        self.host = host
        let members = local.map { HostedUnit(host: host, unit: $0) }.filter { roll.homes[$0.key] == nil } + (roll.visiting[host] ?? [])
        let links = Self.links(members, host: host)
        let settled = Set(members.filter { $0.unit.isSettledLane }.map(\.key))
        func visibleParent(_ key: String) -> String? {
            var cursor = links[key]
            while let parent = cursor, settled.contains(parent) { cursor = links[parent] }
            return cursor
        }
        var parents: [String: String] = [:], summaries: [String: LaneSummary] = [:]
        for member in members {
            let parent = visibleParent(member.key)
            let owner = parent ?? HostedUnit.lanesKey(host)
            if settled.contains(member.key) { summaries[owner, default: LaneSummary()].finished.append(member) }
            else {
                parents[member.key] = parent
                if member.unit.roleName == "lane" { summaries[owner, default: LaneSummary()].running += 1 }
            }
        }
        units = members.filter { !settled.contains($0.key) }
        for owner in units.map(\.key) + [HostedUnit.lanesKey(host)] {
            if let count = roll.omitted[owner] { summaries[owner, default: LaneSummary()].omitted = count }
        }
        self.parents = parents
        self.summaries = summaries.mapValues { summary in
            var sorted = summary
            sorted.finished.sort { ($0.unit.since ?? 0, $1.key) > ($1.unit.since ?? 0, $0.key) }
            return sorted
        }
    }

    private static func links(_ members: [HostedUnit], host: String) -> [String: String] {
        let keys = Set(members.map(\.key))
        let orchestrators = Set(members.filter { $0.unit.roleName == "orchestrator" }.map(\.key))
        let identities = Dictionary(members.compactMap { member in member.unit.unit_id.map { ($0, member.key) } }, uniquingKeysWith: { first, _ in first })
        var links: [String: String] = [:]
        for member in members where member.unit.roleName != "orchestrator" {
            var owner: String?
            if member.unit.owner != nil { owner = member.unit.ownerID.flatMap { identities[$0] } }
            else if let raw = member.unit.parent {
                let parts = raw.split(separator: ":", maxSplits: 1).map(String.init)
                guard let name = parts.last, parts.count == 1 || parts[0] == host else { continue }
                owner = identities[name] ?? host + ":" + name
            }
            if let owner, owner != member.key, keys.contains(owner) { links[member.key] = owner }
        }
        let original = links
        for key in original.keys {
            var seen = Set<String>(), cursor: String? = key
            while let current = cursor {
                if !seen.insert(current).inserted { links[key] = nil; break }
                cursor = original[current]
            }
        }
        for member in members where member.unit.roleName == "lane" {
            var cursor = links[member.key]
            while let key = cursor, !orchestrators.contains(key) { cursor = links[key] }
            if cursor == nil { links[member.key] = nil }
        }
        return links
    }

    var lanesKey: String { HostedUnit.lanesKey(host) }
    var unownedLanes: [HostedUnit] { units.filter { $0.unit.roleName == "lane" && parents[$0.key] == nil } }
    var isEmpty: Bool { units.isEmpty && summaries.isEmpty }
    func parent(of key: String) -> String? { parents[key] }
    func lanes(of key: String) -> LaneSummary { summaries[key] ?? LaneSummary() }
    func isInLanesGroup(_ key: String) -> Bool {
        var root = key
        while let parent = parents[root] { root = parent }
        return unownedLanes.contains { $0.key == root }
    }
    var orchestrators: [(HostedUnit, Int)] {
        var running: [String: Int] = [:]
        for lane in units where lane.unit.roleName == "lane" {
            var cursor = parents[lane.key]
            while let key = cursor { running[key, default: 0] += 1; cursor = parents[key] }
        }
        return units.filter { $0.unit.roleName == "orchestrator" }.map { ($0, running[$0.key, default: 0]) }
    }

    func rows(expanded: Set<String>, matching: ((Unit) -> Bool)? = nil) -> [Row] {
        func ordered(_ rows: [HostedUnit]) -> [HostedUnit] {
            let ranks = ["orchestrator": 0, "lane": 1, "agent": 2]
            return rows.sorted { (ranks[$0.unit.roleName, default: 3], $0.unit.displayName, $0.host) < (ranks[$1.unit.roleName, default: 3], $1.unit.displayName, $1.host) }
        }
        var included = Set(units.filter { matching?($0.unit) ?? true }.map(\.key))
        for key in included {
            var cursor = parents[key]
            while let parent = cursor { included.insert(parent); cursor = parents[parent] }
        }
        var children: [String: [HostedUnit]] = [:]
        var roots: [HostedUnit] = []
        for member in units where included.contains(member.key) {
            if let parent = parents[member.key] { children[parent, default: []].append(member) }
            else { roots.append(member) }
        }
        var result: [Row] = []
        func visit(_ member: HostedUnit, depth: Int, inLanesGroup: Bool = false) {
            let nested = children[member.key] ?? []
            result.append(Row(host: member.host, unit: member.unit, depth: depth, childCount: nested.count, inLanesGroup: inLanesGroup, lanes: lanes(of: member.key)))
            if matching != nil || expanded.contains(member.key) {
                for child in ordered(nested) { visit(child, depth: depth + 1, inLanesGroup: inLanesGroup) }
            }
        }
        for root in ordered(roots) where root.unit.roleName != "lane" { visit(root, depth: 0) }
        if matching != nil || expanded.contains(lanesKey) {
            for root in ordered(roots) where root.unit.roleName == "lane" { visit(root, depth: 1, inLanesGroup: true) }
        }
        return result
    }
}

enum LaneResult {
    static func commitText(_ result: JSONValue?) -> String? {
        guard let commits = result?["commits"], !commits.isNull, commits.array?.isEmpty != true else { return nil }
        guard let items = commits.array else { return commits.display }
        return items.map { item in item.string ?? item["sha"]?.string ?? item["id"]?.string ?? item.display }.joined(separator: "\n")
    }
    struct RecordedLink: Hashable {
        var label: String
        var url: URL
    }
    static func links(_ result: JSONValue?) -> [RecordedLink] {
        var links: [RecordedLink] = [], seen = Set<URL>()
        for key in ["links", "commits", "chips"] {
            for item in result?[key]?.array ?? [] {
                guard let raw = item["url"]?.string, let url = URL(string: raw),
                      ["https", "http"].contains(url.scheme?.lowercased() ?? ""), seen.insert(url).inserted else { continue }
                links.append(RecordedLink(label: item["label"]?.string ?? item["sha"]?.string ?? item["text"]?.string ?? raw, url: url))
            }
        }
        return links
    }
    static func noteLines(_ result: JSONValue?, exec: JSONValue?) -> [String] {
        var lines: [String] = []
        for key in ["blocked", "assumed", "denied"] {
            guard let value = result?[key], !value.isNull else { continue }
            for item in value.array ?? [value] {
                let text: String
                if let question = item["question"]?.string {
                    text = question + (item["recommend"]?.string.map { " — recommend: " + $0 } ?? "")
                } else { text = item.string ?? item.display }
                let prefix = key == "blocked" ? "BLOCKED: " : key == "assumed" ? "ASSUMED(" : "Denied: "
                if key == "assumed" { lines.append(text.hasPrefix("ASSUMED(") ? text : prefix + text + ")") }
                else { lines.append(text.hasPrefix(prefix) ? text : prefix + text) }
            }
        }
        for key in (exec?.object ?? [:]).keys.sorted() {
            let step = exec?[key]
            for denial in step?["denied"]?.array ?? [] { lines.append("Denied: " + denial.display) }
            for line in (step?["last_message"]?.string ?? "").components(separatedBy: .newlines) {
                let line = line.trimmingCharacters(in: .whitespaces)
                if line.hasPrefix("BLOCKED:") || line.hasPrefix("ASSUMED(") { lines.append(line) }
            }
        }
        var seen = Set<String>()
        return lines.filter { seen.insert($0).inserted }
    }
}
