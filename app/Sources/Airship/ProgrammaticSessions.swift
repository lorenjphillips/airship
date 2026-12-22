import Foundation

extension Unit {
    var isCommand: Bool { [kind, process_kind].contains("command") || (roleName == "lane" && runtime?.isEmpty != false) }
    var isFinished: Bool { ["done", "failed", "stopped"].contains(activity ?? "") || result?.object?.isEmpty == false }
    var isLane: Bool { caps?.oneshot ?? (roleName == "lane") }
    var isMoving: Bool { activity == "moving" || move.map { !["done", "rolled_back"].contains($0.state ?? "active") } == true }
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

struct SessionTree {
    struct Row {
        var unit: Unit
        var depth: Int
        var childCount: Int
        var inLanesGroup = false
    }
    let units: [Unit]
    let host: String
    private var parents: [String: String] {
        let names = Set(units.map(\.displayName))
        let orchestrators = Set(units.filter { $0.roleName == "orchestrator" }.map(\.displayName))
        let identities = Dictionary(units.compactMap { unit in unit.unit_id.map { ($0, unit.displayName) } }, uniquingKeysWith: { first, _ in first })
        var links: [String: String] = [:]
        for unit in units {
            guard unit.roleName != "orchestrator", let raw = unit.parent else { continue }
            let name: String
            if raw.contains(":") {
                let parts = raw.split(separator: ":", maxSplits: 1).map(String.init)
                guard parts.count == 2, parts[0] == host else { continue }
                name = parts[1]
            } else { name = raw }
            let resolved = identities[name] ?? name
            if resolved != unit.displayName && names.contains(resolved) { links[unit.displayName] = resolved }
        }
        let original = links
        for name in original.keys {
            var seen = Set<String>(), cursor: String? = name
            while let current = cursor {
                if !seen.insert(current).inserted { links[name] = nil; break }
                cursor = original[current]
            }
        }
        for unit in units where unit.roleName == "lane" {
            var cursor = links[unit.displayName]
            var owned = false
            while let name = cursor {
                if orchestrators.contains(name) { owned = true; break }
                cursor = links[name]
            }
            if !owned { links[unit.displayName] = nil }
        }
        return links
    }
    func parent(of name: String) -> String? { parents[name] }
    var lanesKey: String { host + ":@lanes" }
    var unownedLanes: [Unit] {
        let links = parents
        return units.filter { $0.roleName == "lane" && links[$0.displayName] == nil }
    }
    func isInLanesGroup(_ name: String) -> Bool {
        let links = parents
        var root = name
        while let parent = links[root] { root = parent }
        return unownedLanes.contains { $0.displayName == root }
    }
    func rows(expanded: Set<String>, matching: ((Unit) -> Bool)? = nil) -> [Row] {
        let links = parents
        func ordered(_ rows: [Unit]) -> [Unit] {
            let ranks = ["orchestrator": 0, "lane": 1, "agent": 2]
            return rows.sorted { (ranks[$0.roleName, default: 3], $0.displayName) < (ranks[$1.roleName, default: 3], $1.displayName) }
        }
        var included = Set(units.filter { matching?($0) ?? true }.map(\.displayName))
        for name in included {
            var cursor = links[name]
            while let parent = cursor { included.insert(parent); cursor = links[parent] }
        }
        var children: [String: [Unit]] = [:]
        var roots: [Unit] = []
        for unit in units where included.contains(unit.displayName) {
            if let parent = links[unit.displayName] { children[parent, default: []].append(unit) }
            else { roots.append(unit) }
        }
        var result: [Row] = []
        func visit(_ unit: Unit, depth: Int, inLanesGroup: Bool = false) {
            let nested = children[unit.displayName] ?? []
            result.append(Row(unit: unit, depth: depth, childCount: nested.count, inLanesGroup: inLanesGroup))
            if matching != nil || expanded.contains(host + ":" + unit.displayName) {
                for child in ordered(nested) { visit(child, depth: depth + 1, inLanesGroup: inLanesGroup) }
            }
        }
        for root in ordered(roots) where root.roleName != "lane" { visit(root, depth: 0) }
        if matching != nil || expanded.contains(lanesKey) {
            for root in ordered(roots) where root.roleName == "lane" { visit(root, depth: 1, inLanesGroup: true) }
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
