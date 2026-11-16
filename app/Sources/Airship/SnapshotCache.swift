import Foundation

struct HostSnapshot: Codable {
    var saved: Double
    var status: HostStatus
}

struct HistoryList: Codable { var records: [HistoryEntry]? }

struct CachedSnapshot {
    var inventory: [InventoryHost] = []
    var hosts: [String: HostSnapshot] = [:]
}

final class SnapshotCache: @unchecked Sendable {
    static let delay: TimeInterval = 1.5
    private let directory: URL?
    private let queue = DispatchQueue(label: "airship.snapshots", qos: .utility)
    private var pending: [String: DispatchWorkItem] = [:]

    init(directory: URL?) { self.directory = directory }

    static func fileName(_ host: String) -> String {
        "host-" + Data(host.utf8).map { String(format: "%02x", $0) }.joined() + ".json"
    }

    func load() -> CachedSnapshot {
        var snapshot = CachedSnapshot()
        guard let directory else { return snapshot }
        let decoder = JSONDecoder()
        guard let data = try? Data(contentsOf: directory.appendingPathComponent("inventory.json")),
              let inventory = try? decoder.decode([InventoryHost].self, from: data) else { return snapshot }
        snapshot.inventory = inventory
        for host in inventory.compactMap(\.id) {
            guard let data = try? Data(contentsOf: directory.appendingPathComponent(Self.fileName(host))),
                  let saved = try? decoder.decode(HostSnapshot.self, from: data) else { continue }
            snapshot.hosts[host] = saved
        }
        return snapshot
    }

    func save(inventory: [InventoryHost]) {
        schedule("inventory.json") { try JSONEncoder().encode(inventory) }
    }

    func save(host: String, status: HostStatus, at date: Date = Date()) {
        let snapshot = HostSnapshot(saved: date.timeIntervalSince1970, status: status)
        schedule(Self.fileName(host)) { try JSONEncoder().encode(snapshot) }
    }

    func remove(host: String) {
        schedule(Self.fileName(host)) { nil }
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
        queue.async {
            self.pending[name]?.cancel()
            let work = DispatchWorkItem { [weak self] in
                self?.pending.removeValue(forKey: name)
                let url = directory.appendingPathComponent(name)
                do {
                    guard let data = try encode() else { try? FileManager.default.removeItem(at: url); return }
                    try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
                    try data.write(to: url, options: .atomic)
                } catch {
                    NSLog("Airship: snapshot write failed: \(error.localizedDescription)")
                }
            }
            self.pending[name] = work
            self.queue.asyncAfter(deadline: .now() + Self.delay, execute: work)
        }
    }
}
