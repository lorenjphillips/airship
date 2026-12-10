import Foundation

struct SessionSuggestion: Identifiable, Equatable {
    let host: String
    let name: String
    let title: String
    let folder: String
    let time: Double
    let historyID: String?

    var isLive: Bool { historyID == nil }
    var id: String { (isLive ? "unit:" : "history:") + host + ":" + (historyID ?? name) }
}

enum SuggestionMove { case up, down, left, right }

enum NewThreadSuggestions {
    static func seconds(_ time: Double?) -> Double {
        guard let time, time.isFinite, time > 0 else { return 0 }
        return time > 100_000_000_000 ? time / 1000 : time
    }

    static func sessions(units: [(String, Unit)], history: [(String, HistoryEntry)], limit: Int = 5) -> [SessionSuggestion] {
        let live = units.filter { $0.1.isAlive && ($0.1.parent ?? "").isEmpty }.map { host, unit in
            SessionSuggestion(host: host, name: unit.displayName, title: unit.visibleTitle, folder: unit.dir ?? "",
                              time: max(seconds(unit.since), seconds(unit.started)), historyID: nil)
        }
        let open = Set(units.compactMap { host, unit in unit.session_id.map { host + "|" + $0 } })
        let closed = history.compactMap { host, entry -> SessionSuggestion? in
            guard entry.isResumable, entry.moved_to == nil, entry.role != "lane", let id = entry.id, !id.isEmpty,
                  let session = entry.session_id, !session.isEmpty, !open.contains(host + "|" + session) else { return nil }
            return SessionSuggestion(host: host, name: entry.name ?? id, title: entry.visibleTitle, folder: entry.cwd ?? "",
                                     time: max(seconds(entry.closed), seconds(entry.started)), historyID: id)
        }
        var seen = Set<String>()
        return (live + closed).sorted { $0.time != $1.time ? $0.time > $1.time : $0.id < $1.id }
            .filter { seen.insert($0.id).inserted }.prefix(max(0, limit)).map { $0 }
    }

    static func folders(index: ProjectIndex, snapshot: LaunchSnapshot, limit: Int = 6) -> [ProjectEntry] {
        var seen = Set<String>()
        var rows = index.recents(limit: limit).filter { seen.insert(($0.host ?? "") + "|" + ($0.path ?? "")).inserted }
        for host in snapshot.hosts where rows.count < limit {
            guard let id = host.host, let path = host.last?.cwd, !path.isEmpty, seen.insert(id + "|" + path).inserted else { continue }
            rows.append(snapshot.projects.first { $0.host == id && $0.path == path } ?? ProjectEntry(host: id, path: path, last: host.last))
        }
        return rows
    }

    static func move(_ current: Int?, _ key: SuggestionMove, sessions: Int, folders: Int) -> Int? {
        let total = sessions + folders
        guard total > 0 else { return nil }
        guard let current, current >= 0, current < total else { return key == .down ? 0 : nil }
        switch key {
        case .down: return min(current + 1, total - 1)
        case .up: return current == 0 ? nil : current - 1
        case .right: return current < sessions && folders > 0 ? sessions + min(current, folders - 1) : current
        case .left: return current >= sessions && sessions > 0 ? min(current - sessions, sessions - 1) : current
        }
    }

    static func detail(_ parts: [String?]) -> String {
        parts.compactMap { $0 }.filter { !$0.isEmpty }.joined(separator: " · ")
    }
}
