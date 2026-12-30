import Foundation

struct HostSnapshot: Codable {
    var saved: Double
    var status: HostStatus
}

struct HistoryList: Codable { var records: [HistoryEntry]? }

struct CachedSnapshot: Sendable {
    var inventory: [InventoryHost] = []
    var hosts: [String: HostSnapshot] = [:]
}

final class SnapshotCache: @unchecked Sendable {
    static let delay: TimeInterval = 1.5
    static let hostDelay: TimeInterval = 20
    static let refresh: TimeInterval = 600
    private let directory: URL?
    private let queue = DispatchQueue(label: "airship.snapshots", qos: .utility)
    private var pending: [String: DispatchWorkItem] = [:]
    private var encoders: [String: () throws -> Data?] = [:]
    private var kept: [String: (content: HostStatus, at: Date)] = [:]
    private(set) var writes = 0

    static func durable(_ status: HostStatus) -> HostStatus {
        var value = FrameDiff.content(status)
        value.metrics = nil
        return value
    }

    init(directory: URL?) { self.directory = directory }

    static func fileName(_ host: String) -> String {
        "host-" + Data(host.utf8).map { String(format: "%02x", $0) }.joined() + ".json"
    }

    var enabled: Bool { directory != nil }

    func load(read: CacheReader = { try? Data(contentsOf: $0) }) -> CachedSnapshot {
        var snapshot = CachedSnapshot()
        guard let directory else { return snapshot }
        let decoder = JSONDecoder()
        guard let data = read(directory.appendingPathComponent("inventory.json")),
              let inventory = try? decoder.decode([InventoryHost].self, from: data) else { return snapshot }
        snapshot.inventory = inventory
        for host in inventory.compactMap(\.id) {
            if Task.isCancelled { break }
            guard let data = read(directory.appendingPathComponent(Self.fileName(host))),
                  let saved = try? decoder.decode(HostSnapshot.self, from: data),
                  saved.status.id == nil || saved.status.id == host else { continue }
            snapshot.hosts[host] = saved
        }
        return snapshot
    }

    func save(inventory: [InventoryHost]) {
        schedule("inventory.json") { try JSONEncoder().encode(inventory) }
    }

    func save(host: String, status: HostStatus, at date: Date = Date()) {
        guard let directory else { return }
        let name = Self.fileName(host)
        queue.async {
            let content = Self.durable(status)
            if let last = self.kept[name], last.content == content, date.timeIntervalSince(last.at) < Self.refresh { return }
            self.kept[name] = (content, date)
            let snapshot = HostSnapshot(saved: date.timeIntervalSince1970, status: status)
            self.enqueue(name, in: directory, after: Self.hostDelay) { try JSONEncoder().encode(snapshot) }
        }
    }

    func remove(host: String) {
        let name = Self.fileName(host)
        queue.async { self.kept.removeValue(forKey: name) }
        schedule(name) { nil }
    }

    func flush() {
        queue.sync {
            let work = pending.values
            pending.removeAll()
            for item in work { item.perform(); item.cancel() }
        }
    }

    private func schedule(_ name: String, _ encode: @escaping () throws -> Data?) {
        guard let directory else { return }
        queue.async { self.enqueue(name, in: directory, after: Self.delay, encode) }
    }

    private func enqueue(_ name: String, in directory: URL, after delay: TimeInterval, _ encode: @escaping () throws -> Data?) {
        encoders[name] = encode
        guard pending[name] == nil else { return }
        let work = DispatchWorkItem { [weak self] in
            guard let self, let encode = self.encoders.removeValue(forKey: name) else { return }
            self.pending.removeValue(forKey: name)
            let url = directory.appendingPathComponent(name)
            do {
                guard let data = try encode() else { try? FileManager.default.removeItem(at: url); return }
                try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
                try data.write(to: url, options: .atomic)
                self.writes += 1
            } catch {
                NSLog("Airship: snapshot write failed: \(error.localizedDescription)")
            }
        }
        pending[name] = work
        queue.asyncAfter(deadline: .now() + delay, execute: work)
    }
}
