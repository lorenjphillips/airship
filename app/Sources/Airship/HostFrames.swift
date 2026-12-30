import Foundation
import Observation

@Observable final class HostFrame {
    var status: HostStatus
    init(_ status: HostStatus) { self.status = status }
}

@MainActor @Observable final class UnitRow {
    var unit: Unit
    let activity: ActivityPresentation
    init(_ unit: Unit) { self.unit = unit; activity = ActivityPresentation(unit) }
}

@Observable final class HostFrames: ExpressibleByDictionaryLiteral {
    private(set) var keys: [String] = []
    @ObservationIgnored private var rows: [String: HostFrame] = [:]
    @ObservationIgnored var onChange: ((String) -> Void)?

    init() {}
    init(dictionaryLiteral elements: (String, HostStatus)...) {
        for (host, status) in elements { rows[host] = HostFrame(status) }
        keys = rows.keys.sorted()
    }

    subscript(host: String) -> HostStatus? {
        get {
            _ = keys
            return rows[host]?.status
        }
        set {
            guard let newValue else { removeValue(forKey: host); return }
            if let row = rows[host] {
                guard row.status != newValue else { return }
                row.status = newValue
            } else {
                rows[host] = HostFrame(newValue)
                keys = rows.keys.sorted()
            }
            onChange?(host)
        }
    }

    func insertCached(_ snapshots: [String: HostSnapshot]) {
        for (host, saved) in snapshots where rows[host] == nil { rows[host] = HostFrame(saved.status) }
        keys = rows.keys.sorted()
    }

    var isEmpty: Bool { keys.isEmpty }
    var values: [HostStatus] { keys.compactMap { rows[$0]?.status } }

    @discardableResult func removeValue(forKey host: String) -> HostStatus? {
        guard let row = rows.removeValue(forKey: host) else { return nil }
        keys = rows.keys.sorted()
        onChange?(host)
        return row.status
    }

    func replace(with other: HostFrames) {
        guard other !== self else { return }
        for host in keys where other.rows[host] == nil { removeValue(forKey: host) }
        for host in other.keys { self[host] = other.rows[host]?.status }
    }
}

struct HostReports {
    let generation = UUID()
    private var timestamps: [String: Double] = [:]
    private(set) var confirmed: Set<String> = []

    mutating func accept(_ host: String, timestamp: Double?, healthy: Bool) -> Bool {
        if let timestamp {
            if let newest = timestamps[host], timestamp < newest { return false }
            timestamps[host] = timestamp
        }
        if healthy { confirmed.insert(host) } else { confirmed.remove(host) }
        return true
    }

    mutating func forget(_ host: String) {
        timestamps[host] = nil
        confirmed.remove(host)
    }
}

extension AirshipStore {
    func isStale(_ host: String, now: Date? = nil) -> Bool {
        guard let now else { return frames[host] == nil || staleHosts.contains(host) }
        return stale(host, now: now)
    }

    func stale(_ host: String, now: Date) -> Bool {
        guard feedUp, let frame = frames[host], frame.reachable != false, frame.error == nil,
              !startup.cachedHosts.contains(host), mock || !feedsEnabled || reports.confirmed.contains(host) else { return true }
        return now.timeIntervalSince(lastSeen[host] ?? .distantPast) >= Double(feedInterval * 2)
    }

    var localConnectionHost: String { localHost ?? inventory.first(where: \.isLocal)?.id ?? "local" }

    func mutationBlock(_ host: String) -> String? {
        canMutate(host) ? nil : "Waiting for a status report from " + host
    }

    func canMutate(_ host: String) -> Bool {
        guard active else { return false }
        let host = host == "local" ? localConnectionHost : host
        if mock || !feedsEnabled { return !startup.cachedHosts.contains(host) && frames[host]?.reachable != false }
        return connection == .connected && !isStale(host)
    }
}
