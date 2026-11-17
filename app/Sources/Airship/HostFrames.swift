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
