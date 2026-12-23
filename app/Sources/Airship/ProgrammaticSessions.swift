import Foundation

extension Unit {
    var isCommand: Bool { [kind, process_kind].contains("command") || (roleName == "lane" && runtime?.isEmpty != false) }
    var isFinished: Bool { ["done", "failed", "stopped"].contains(activity ?? "") || result?.object?.isEmpty == false }
    var isLane: Bool { caps?.oneshot ?? (roleName == "lane") }
    var worksFromBrief: Bool { process_kind.map { $0 == "runner" } ?? isLane }
    var isMoving: Bool { activity == "moving" || move.map { !["done", "rolled_back"].contains($0.state ?? "active") } == true }
    var isSettledLane: Bool {
        guard roleName == "lane", !isMoving, lane?["status"]?.string != "working" else { return false }
        guard let phase else { return isFinished }
        return ["stopped", "closed"].contains(phase) || ["done", "failed"].contains(activity ?? "")
    }
    var ownerID: String? {
        guard let owner, !owner.isEmpty, owner != "operator" else { return nil }
        return owner.split(separator: ":", maxSplits: 1).last.map(String.init)
    }
    var isTypeable: Bool { !worksFromBrief && !isCommand && (!isFinished || isMoving) }
}

enum ComposerAction: String, CaseIterable, Identifiable {
    case messageOrchestrator = "Message Orchestrator", restart = "Restart", retry = "Retry", openTerminal = "Open Terminal"
    var id: String { rawValue }
}

enum ComposerState: Equatable {
    case ready, missing, lane, command, finished, stopped, connecting, offline, moving

    init(_ unit: Unit?, reachable: Bool, connecting: Bool = false) {
        guard let unit else { self = connecting ? .connecting : .missing; return }
        if unit.isCommand || unit.worksFromBrief { self = unit.isFinished ? .finished : unit.isCommand ? .command : .lane }
        else if !unit.isTypeable { self = unit.isLane ? .finished : .stopped }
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

struct LaneHold: Equatable {
    let label: String
    let detail: String
    var needsRestart = false

    init?(_ unit: Unit, decisions: [Decision] = []) {
        guard unit.isSettledLane else { return nil }
        if let held = unit.lane?["held"], let reason = held["reason"]?.string {
            let message = held["message"]?.string ?? ""
            switch reason {
            case "interrupted": label = "Interrupted"
            case "close_failed": label = "Could not close"
            case "question": label = "Unanswered question"
            case "unsaved_work": label = Self.unsaved(message)
            default: label = "Needs attention"
            }
            detail = message.isEmpty ? label : message
            needsRestart = ["interrupted", "close_failed"].contains(reason)
            return
        }
        let asked = decisions.first { ($0.status == nil || $0.status == "open") && $0.asker?.unit == unit.displayName }
        let left = unit.result?["blocked"].flatMap { $0.array ?? ($0.isNull || $0.string?.isEmpty == true ? [] : [$0]) }?.first
        if asked != nil || unit.blocked != nil || left != nil {
            label = "Unanswered question"
            detail = asked?.question ?? unit.blocked?.text ?? left.map { $0["question"]?.string ?? $0.string ?? $0.display } ?? label
        } else if let reason = unit.reason, reason.contains(" was kept") {
            label = Self.unsaved(reason)
            detail = reason
        } else { return nil }
    }
    private static func unsaved(_ reason: String) -> String {
        reason.contains("uncommitted") ? "Uncommitted changes" : reason.contains("unpushed") ? "Unpushed commits" : "Unsaved work"
    }
}

struct LaneRoll: Equatable {
    private(set) var homes: [String: String] = [:]
    private(set) var visiting: [String: [HostedUnit]] = [:]
    private(set) var held: [String: LaneHold] = [:]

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
            for lane in status?.units ?? [] where lane.roleName == "lane" {
                let row = HostedUnit(host: host, unit: lane)
                if let hold = LaneHold(lane, decisions: status?.decisions ?? []) { held[row.key] = hold }
                guard let home = orchestrator(lane.ownerID)?.host, home != host else { continue }
                homes[row.key] = home
                visiting[home, default: []].append(row)
            }
        }
    }
}

struct SessionTree {
    struct Row {
        var host: String
        var unit: Unit
        var depth: Int
        var childCount: Int
        var inLanesGroup = false
        var hold: LaneHold?
        var heldBelow = 0
        var key: String { host + ":" + unit.displayName }
    }
    let host: String
    let units: [HostedUnit]
    private let parents: [String: String]
    private let held: [String: LaneHold]

    init(units local: [Unit], host: String, roll: LaneRoll = LaneRoll()) {
        self.host = host
        let members = local.map { HostedUnit(host: host, unit: $0) }.filter { roll.homes[$0.key] == nil } + (roll.visiting[host] ?? [])
        let links = Self.links(members, host: host)
        held = roll.held
        let settled = Set(members.filter { $0.unit.isSettledLane && roll.held[$0.key] == nil }.map(\.key))
        func visibleParent(_ key: String) -> String? {
            var cursor = links[key]
            while let parent = cursor, settled.contains(parent) { cursor = links[parent] }
            return cursor
        }
        units = members.filter { !settled.contains($0.key) }
        parents = Dictionary(uniqueKeysWithValues: Set(units.map(\.key)).compactMap { key in visibleParent(key).map { (key, $0) } })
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
    var heldUnowned: Int { units.filter { held[$0.key] != nil && isInLanesGroup($0.key) }.count }
    var unownedLanes: [HostedUnit] { units.filter { $0.unit.roleName == "lane" && parents[$0.key] == nil } }
    var isEmpty: Bool { units.isEmpty }
    func parent(of key: String) -> String? { parents[key] }
    func isInLanesGroup(_ key: String) -> Bool {
        var root = key
        while let parent = parents[root] { root = parent }
        return unownedLanes.contains { $0.key == root }
    }
    var orchestrators: [(HostedUnit, Int)] {
        var running: [String: Int] = [:]
        for lane in units where lane.unit.roleName == "lane" && !lane.unit.isSettledLane {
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
        func holds(below key: String) -> Int {
            (children[key] ?? []).reduce(0) { $0 + (held[$1.key] == nil ? 0 : 1) + holds(below: $1.key) }
        }
        func visit(_ member: HostedUnit, depth: Int, inLanesGroup: Bool = false) {
            let nested = children[member.key] ?? [], open = matching != nil || expanded.contains(member.key)
            result.append(Row(host: member.host, unit: member.unit, depth: depth, childCount: nested.count, inLanesGroup: inLanesGroup, hold: held[member.key], heldBelow: open ? 0 : holds(below: member.key)))
            if open {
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
