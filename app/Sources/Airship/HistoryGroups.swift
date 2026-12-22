import Foundation

struct HistoryRow: Equatable, Identifiable {
    let id: String
    let host: String?
    let title: String
    var entry: HistoryEntry?
    var isGroup = false

    init(host: String, entry: HistoryEntry) {
        id = host + ":" + (entry.id ?? entry.name ?? "")
        self.host = host; title = entry.visibleTitle; self.entry = entry
    }
    init(group id: String, host: String?, title: String) {
        self.id = "group:" + id; self.host = host; self.title = title; isGroup = true
    }
    var closed: Double { entry?.closed ?? 0 }
    var questions: [String] {
        (entry?.result?["blocked"]?.array ?? []).prefix(2).compactMap { item in
            guard let question = item["question"]?.string ?? item.string, !question.isEmpty else { return nil }
            guard let recommend = item["recommend"]?.string, !recommend.isEmpty else { return question }
            return question + " — recommend: " + recommend
        }
    }
    var detail: String {
        let summary = entry?.result?["summary"]?.string ?? ""
        return ([summary.isEmpty ? entry?.last_line ?? "" : summary] + questions).filter { !$0.isEmpty }.joined(separator: "\n")
    }
    var symbol: String {
        guard let entry else { return id == HistoryGroup.yours ? "person" : "person.2" }
        return entry.failed ? "xmark.circle" : "checkmark.circle"
    }
}

struct HistoryGroup: Equatable, Identifiable {
    static let yours = "group:operator"
    var row: HistoryRow
    var rows: [HistoryRow]
    var id: String { row.id }
    var newest: Double { rows.reduce(row.closed) { max($0, $1.closed) } }

    static func groups(_ records: [(String, HistoryEntry)], units: [(String, Unit)]) -> [HistoryGroup] {
        struct Known { let host: String, title: String, role: String, owner: String? }
        var known: [String: Known] = [:]
        let sorted = records.map { HistoryRow(host: $0.0, entry: $0.1) }.sorted { ($0.closed, $1.id) > ($1.closed, $0.id) }
        for (host, unit) in units {
            if let id = unit.unit_id { known[id] = Known(host: host, title: unit.visibleTitle, role: unit.roleName, owner: unit.ownerID) }
        }
        for row in sorted {
            guard let entry = row.entry, let id = entry.unit_id, let host = row.host else { continue }
            if known[id] == nil { known[id] = Known(host: host, title: row.title, role: entry.role ?? "agent", owner: Unit(owner: entry.owner).ownerID) }
        }
        func owner(of entry: HistoryEntry) -> String? {
            var seen = Set<String>()
            var cursor = Unit(owner: entry.owner).ownerID ?? (entry.owner == nil ? entry.unit_id.flatMap { known[$0]?.owner } : nil)
            while let id = cursor, seen.insert(id).inserted {
                guard let found = known[id], found.role != "orchestrator" else { return id }
                cursor = found.owner
            }
            return nil
        }
        var leaders: [String: HistoryRow] = [:], members: [String: [HistoryRow]] = [:], titles: [String: String] = [:]
        for row in sorted {
            guard let entry = row.entry else { continue }
            if entry.role == "orchestrator" {
                let key = entry.unit_id ?? row.id
                if leaders[key] == nil { leaders[key] = row } else { members[key, default: []].append(row) }
            } else {
                let key = owner(of: entry) ?? "operator"
                members[key, default: []].append(row)
                if titles[key] == nil, key == Unit(owner: entry.owner).ownerID, let title = entry.owner_title, !title.isEmpty { titles[key] = title }
            }
        }
        return Set(leaders.keys).union(members.keys).map { key in
            let title = key == "operator" ? "Started by you" : known[key]?.title ?? titles[key] ?? "Closed orchestrator"
            var row = leaders[key] ?? HistoryRow(group: key, host: known[key]?.host, title: title)
            row.isGroup = true
            return HistoryGroup(row: row, rows: members[key] ?? [])
        }
        .sorted { ($1.id == yours ? 1 : 0, $0.newest, $1.id) > ($0.id == yours ? 1 : 0, $1.newest, $0.id) }
    }

    func filtered(_ matches: ([String?]) -> Bool) -> HistoryGroup? {
        func hit(_ row: HistoryRow) -> Bool { matches([row.title, row.entry?.name, row.entry?.id]) }
        if hit(row) { return self }
        let kept = rows.filter(hit)
        return kept.isEmpty ? nil : HistoryGroup(row: row, rows: kept)
    }
}
