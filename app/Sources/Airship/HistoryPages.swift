import Foundation

struct HistoryPages {
    static let limit = 200
    private var recent: [String: [HistoryEntry]] = [:]
    private var loaded: Set<String> = []

    func isLoaded(_ host: String) -> Bool { loaded.contains(host) }
    func recent(_ host: String) -> [HistoryEntry]? { recent[host] }
    mutating func note(_ rows: [HistoryEntry], host: String) { recent[host] = rows }
    mutating func load(_ host: String) { loaded.insert(host) }
    mutating func remove(_ host: String) { recent[host] = nil; loaded.remove(host) }

    static func merge(_ recent: [HistoryEntry], older: [HistoryEntry]) -> [HistoryEntry] {
        guard let last = recent.last else { return [] }
        func key(_ entry: HistoryEntry) -> (Double, String) { (entry.closed ?? 0, entry.id ?? "") }
        return Array((recent + older.filter { key($0) < key(last) }).prefix(limit))
    }

    static func missesRows(_ recent: [HistoryEntry], after shown: [HistoryEntry]) -> Bool {
        !recent.isEmpty && !shown.isEmpty && Set(recent.map(\.id)).isDisjoint(with: shown.map(\.id))
    }
}

extension AirshipStore {
    func pagedHistory(_ host: String, recent: [HistoryEntry]?) -> [HistoryEntry]? {
        guard let recent else { return nil }
        historyPages.note(recent, host: host)
        guard historyPages.isLoaded(host), let shown = frames[host]?.history else { return recent }
        if HistoryPages.missesRows(recent, after: shown) { reloadHistory(host) }
        return HistoryPages.merge(recent, older: shown)
    }

    func loadHistory(_ hosts: Set<String>) {
        for host in hosts.sorted() where isAnswering(host) { reloadHistory(host, report: true) }
    }

    func reloadHistory(_ host: String, report: Bool = false) {
        guard feedsEnabled, !mock else { return }
        let id = launchID, args = ["history", "ls", "--limit", String(HistoryPages.limit)]
        let before = historyPages.recent(host)
        let reading = UUID(); readGenerations["history|" + host] = reading
        Task {
            let e = await cli.retrying(args, host: host) { self.launchID == id && self.readGenerations["history|" + host] == reading }
            guard launchID == id, readGenerations["history|" + host] == reading, frames[host] != nil else { return }
            guard e.succeeded, let records = e.data(as: HistoryList.self)?.records else {
                if CLIArgs.transientFailure(e) { historyUnits.removeValue(forKey: host) }
                if report, !e.succeeded { show(e, args: args, host: host) }
                return
            }
            let recent = historyPages.recent(host)
            historyPages.load(host)
            frames[host]?.history = recent == before ? records : HistoryPages.merge(recent ?? [], older: records)
            if let status = frames[host], status.reachable != false, status.error == nil { snapshots.save(host: host, status: status) }
        }
    }
}
