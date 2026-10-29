import Foundation

extension Unit {
    var isCommand: Bool { kind == "command" || (roleName == "lane" && runtime?.isEmpty != false) }
    // ASSUMED(A recorded result ends programmatic input before activity catches up.)
    var isFinished: Bool { ["done", "failed", "stopped"].contains(activity ?? "") || result?.object?.isEmpty == false }
    // ASSUMED(All lanes and parented agents are programmatic, including orphaned children.)
    var isProgrammatic: Bool { roleName == "lane" || parent?.isEmpty == false || kind == "runner" }
    var takeoverIdentity: String { (session_id ?? "unknown") + "|" + (started.map { String($0) } ?? "unknown") }
    func allowsComposition(takenOver: Bool) -> Bool {
        !isFinished && !isCommand && (!needsTakeover || takenOver)
    }
    var needsTakeover: Bool { isProgrammatic && !isCommand && !isFinished }
}

/// Host-local parent graph. Invalid references and cycles remain accessible as roots.
struct SessionTree {
    struct Row {
        var unit: Unit
        var depth: Int
        // ASSUMED(Parent counts show direct children; each nested branch owns its count.)
        var childCount: Int
    }
    let units: [Unit]
    let host: String
    private var parents: [String: String] {
        let names = Set(units.map(\.displayName))
        var links: [String: String] = [:]
        for unit in units {
            guard let raw = unit.parent else { continue }
            let name: String
            if raw.contains(":") {
                let parts = raw.split(separator: ":", maxSplits: 1).map(String.init)
                guard parts.count == 2, parts[0] == host else { continue }
                name = parts[1]
            } else { name = raw }
            if name != unit.displayName && names.contains(name) { links[unit.displayName] = name }
        }
        // ASSUMED(Cyclic parent records are roots rather than hiding any units.)
        let original = links
        for name in original.keys {
            var seen = Set<String>(), cursor: String? = name
            while let current = cursor {
                if !seen.insert(current).inserted { links[name] = nil; break }
                cursor = original[current]
            }
        }
        return links
    }
    func parent(of name: String) -> String? { parents[name] }
    func rows(expanded: Set<String>, matching: ((Unit) -> Bool)? = nil) -> [Row] {
        let links = parents
        func ordered(_ rows: [Unit]) -> [Unit] {
            let ranks = ["orchestrator": 0, "lane": 1, "agent": 2]
            return rows.sorted { (ranks[$0.roleName, default: 3], $0.displayName) < (ranks[$1.roleName, default: 3], $1.displayName) }
        }
        if let matching { return ordered(units.filter(matching)).map { Row(unit: $0, depth: 0, childCount: 0) } }
        func visit(_ unit: Unit, depth: Int) -> [Row] {
            let children = ordered(units.filter { links[$0.displayName] == unit.displayName })
            return [Row(unit: unit, depth: depth, childCount: children.count)] +
                (expanded.contains(host + ":" + unit.displayName) ? children.flatMap { visit($0, depth: depth + 1) } : [])
        }
        return ordered(units.filter { links[$0.displayName] == nil }).flatMap { visit($0, depth: 0) }
    }
}

/// Format optional framework notes without imposing a framework schema on the core.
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
