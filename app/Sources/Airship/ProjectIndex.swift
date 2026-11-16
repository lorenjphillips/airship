import Foundation

enum ProjectPath {
    static func abbreviated(_ path: String) -> String {
        if path.isEmpty || path == "~" { return "~" }
        let parts = path.split(separator: "/", omittingEmptySubsequences: true)
        guard path.hasPrefix("/"), parts.count >= 2, parts[0] == "Users" || parts[0] == "home" else { return path }
        return parts.count == 2 ? "~" : "~/" + parts.dropFirst(2).joined(separator: "/")
    }

    static func name(_ path: String) -> String {
        if path.isEmpty || path == "~" { return "Home" }
        let last = (path as NSString).lastPathComponent
        return last.isEmpty || last == "/" ? path : last
    }

    static func looksLikePath(_ query: String) -> Bool { query.hasPrefix("/") || query.hasPrefix("~") }

    static func split(_ query: String) -> (directory: String, prefix: String) {
        guard let slash = query.lastIndex(of: "/") else { return ("~", query == "~" ? "" : String(query.dropFirst())) }
        let directory = String(query[..<slash])
        return (directory.isEmpty ? "/" : directory, String(query[query.index(after: slash)...]))
    }

    static func age(_ time: Double?, now: Double = Date().timeIntervalSince1970) -> String? {
        guard let time, time > 0 else { return nil }
        let seconds = max(0, now - time)
        if seconds < 3600 { return "\(max(1, Int(seconds / 60)))m" }
        if seconds < 86400 { return "\(Int(seconds / 3600))h" }
        if seconds < 86400 * 60 { return "\(Int(seconds / 86400))d" }
        return "\(Int(seconds / (86400 * 30)))mo"
    }
}

struct ProjectCandidate: Sendable {
    let entry: ProjectEntry
    let fields: [FuzzyText]
    let frecency: Double
}

struct ProjectIndex: Sendable {
    static let weights = [30, 0, 12]
    let candidates: [ProjectCandidate]

    init(projects: [ProjectEntry], labels: [String: String], now: Double = Date().timeIntervalSince1970) {
        candidates = projects.compactMap { entry in
            guard let path = entry.path, let host = entry.host else { return nil }
            let name = entry.name ?? ProjectPath.name(path)
            return ProjectCandidate(entry: entry, fields: [FuzzyText(name), FuzzyText(ProjectPath.abbreviated(path)), FuzzyText((labels[host] ?? host) + " " + host)],
                                    frecency: ProjectIndex.frecency(uses: entry.uses, lastUsed: entry.last_used, now: now))
        }
    }

    static func frecency(uses: Int?, lastUsed: Double?, now: Double) -> Double {
        guard let lastUsed, lastUsed > 0 else { return 0 }
        let days = max(0, now - lastUsed) / 86400
        return Double(max(uses ?? 1, 1)) * pow(0.5, days / 14)
    }

    func search(_ text: String, host: String? = nil, current: String = "", limit: Int = 50) -> [ProjectEntry] {
        let query = FuzzyQuery(text)
        guard !query.isEmpty else { return [] }
        var hits: [(Int, Int)] = []
        hits.reserveCapacity(64)
        for (offset, candidate) in candidates.enumerated() {
            if let host, candidate.entry.host != host { continue }
            guard let score = FuzzyMatch.score(query, in: candidate.fields, weights: Self.weights) else { continue }
            hits.append((score + Int(min(candidate.frecency, 8) * 6) + (candidate.entry.host == current ? 3 : 0), offset))
        }
        hits.sort { $0.0 != $1.0 ? $0.0 > $1.0 : $0.1 < $1.1 }
        return hits.prefix(limit).map { candidates[$0.1].entry }
    }

    func recents(host: String? = nil, limit: Int = 8) -> [ProjectEntry] {
        candidates.filter { $0.frecency > 0 && (host == nil || $0.entry.host == host) }
            .sorted { $0.frecency > $1.frecency }.prefix(limit).map(\.entry)
    }

    func all(host: String, excluding: Set<String> = [], limit: Int = 60) -> [ProjectEntry] {
        candidates.filter { $0.entry.host == host && !excluding.contains($0.entry.path ?? "") }
            .sorted { ($0.frecency, $1.fields[0].folded.count) > ($1.frecency, $0.fields[0].folded.count) }
            .prefix(limit).map(\.entry)
    }
}
