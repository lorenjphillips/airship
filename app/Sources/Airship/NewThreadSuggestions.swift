import Foundation

struct SessionSuggestion: Identifiable, Equatable {
    let host: String
    let name: String
    let title: String
    let folder: String
    let time: Double
    let historyID: String?
    var session = ""

    var isLive: Bool { historyID == nil }
    var id: String { (isLive ? "unit:" : "history:") + host + ":" + (historyID ?? name) }
}

struct SuggestionItem: Identifiable, Equatable {
    enum Choice: Equatable { case session(SessionSuggestion), folder(ProjectEntry) }
    let choice: Choice
    let symbol: String
    let title: String
    let detail: String
    let trailing: String
    let state: String
    var checked = false
    var blocked: String?
    let help: String

    var id: String {
        switch choice {
        case .session(let row): row.id
        case .folder(let entry): "folder:" + (entry.host ?? "") + ":" + (entry.path ?? "")
        }
    }
    var spoken: String { [title, detail, state].filter { !$0.isEmpty }.joined(separator: ", ") }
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
                                     time: max(seconds(entry.closed), seconds(entry.started)), historyID: id, session: session)
        }
        var seen = Set<String>()
        return (live + closed).sorted { $0.time != $1.time ? $0.time > $1.time : $0.id < $1.id }
            .filter { seen.insert($0.isLive ? $0.id : "session:" + $0.host + "|" + $0.session).inserted }.prefix(max(0, limit)).map { $0 }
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

    static func item(_ row: SessionSuggestion, label: String, stale: Bool, connected: Bool, now: Double = Date().timeIntervalSince1970) -> SuggestionItem {
        let blocked = !row.isLive && !connected
        let folder = row.folder.isEmpty ? nil : ProjectPath.name(row.folder)
        return SuggestionItem(choice: .session(row), symbol: row.isLive ? "bubble.left" : "clock.arrow.circlepath", title: row.title,
                              detail: detail([label, folder, blocked ? "not connected" : stale ? "not reporting" : nil]),
                              trailing: row.isLive ? "open" : ProjectPath.age(row.time, now: now) ?? "",
                              state: row.isLive ? "open" : spokenAge(row.time, now: now).map { "closed " + $0 } ?? "closed",
                              blocked: blocked ? "Not connected to " + label : nil,
                              help: row.isLive ? "Open this thread" : "Resume this thread")
    }

    static func item(_ entry: ProjectEntry, label: String, reachable: Bool, target: LaunchTarget, now: Double = Date().timeIntervalSince1970) -> SuggestionItem {
        let path = entry.path ?? "", checked = entry.host == target.host && path == target.cwd
        return SuggestionItem(choice: .folder(entry), symbol: entry.repository == true ? "folder.badge.gearshape" : "folder", title: entry.name ?? ProjectPath.name(path),
                              detail: detail([label, ProjectPath.abbreviated(path), reachable ? nil : "not reachable"]),
                              trailing: ProjectPath.age(entry.last_used, now: now) ?? "",
                              state: checked ? "current folder" : spokenAge(entry.last_used, now: now).map { "used " + $0 } ?? "",
                              checked: checked, blocked: reachable ? nil : label + " is not reachable", help: "Start in this folder on " + label)
    }

    static func spokenAge(_ time: Double?, now: Double = Date().timeIntervalSince1970) -> String? {
        let time = seconds(time), elapsed = max(0, now - time)
        guard time > 0, elapsed.isFinite else { return nil }
        if elapsed < 60 { return "just now" }
        let units: [(limit: Double, size: Double, name: String)] = [(3600, 60, "minute"), (86400, 3600, "hour"), (86400 * 60, 86400, "day"), (.infinity, 86400 * 30, "month")]
        guard let unit = units.first(where: { elapsed < $0.limit }) else { return nil }
        let count = Int(elapsed / unit.size)
        return "\(count) \(unit.name)\(count == 1 ? "" : "s") ago"
    }

    static func move(_ current: String?, _ key: SuggestionMove, sessions: [SuggestionItem], folders: [SuggestionItem]) -> String? {
        let rows = sessions + folders
        guard let current, let index = rows.firstIndex(where: { $0.id == current }) else {
            return key == .down ? rows.first { $0.blocked == nil }?.id : nil
        }
        func nearest(_ group: [SuggestionItem], _ position: Int) -> String {
            group.enumerated().filter { $0.element.blocked == nil }.min { abs($0.offset - position) < abs($1.offset - position) }?.element.id ?? current
        }
        switch key {
        case .down: return rows[(index + 1)...].first { $0.blocked == nil }?.id ?? current
        case .up: return rows[..<index].last { $0.blocked == nil }?.id
        case .right: return index < sessions.count ? nearest(folders, index) : current
        case .left: return index >= sessions.count ? nearest(sessions, index - sessions.count) : current
        }
    }

    static func detail(_ parts: [String?]) -> String {
        parts.compactMap { $0 }.filter { !$0.isEmpty }.joined(separator: " · ")
    }
}
