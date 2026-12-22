import Foundation
import Observation

enum NotificationClass: String, CaseIterable, Codable {
    case needsYou = "needs_you", finished, machine, activity

    init(_ event: HostEvent) {
        if let known = event.attention.flatMap(Self.init(rawValue:)) { self = known; return }
        self = ["decision", "blocked", "restart_giveup"].contains(event.type ?? "") ? .needsYou : .activity
    }
    var title: String {
        switch self { case .needsYou: "Needs you"; case .finished: "Work finished"; case .machine: "Machine problems"; case .activity: "Lane activity" }
    }
    var detail: String {
        switch self {
        case .needsYou: "Questions and approvals that wait for you. Also counted on the Dock icon."
        case .finished: "An orchestrator and all its lanes are done, or a lane you started has ended."
        case .machine: "A machine has not reported, or has been low on memory, for 5 minutes."
        case .activity: "Lanes starting, ending and restarting under an orchestrator."
        }
    }
    var standard: NotificationStyle {
        switch self { case .needsYou: .sound; case .finished, .machine: .banner; case .activity: .off }
    }
}

enum NotificationStyle: String, CaseIterable {
    case off, banner, sound
    var title: String { switch self { case .off: "Off"; case .banner: "Banner"; case .sound: "Banner and sound" } }
}

@MainActor @Observable final class NotificationPreferences {
    private(set) var pausedUntil: Date?
    private var styles: [NotificationClass: NotificationStyle] = [:]
    @ObservationIgnored private let defaults: UserDefaults?
    private static let pauseKey = "notifications.pausedUntil"
    private static func key(_ kind: NotificationClass) -> String { "notifications." + kind.rawValue }

    init(_ defaults: UserDefaults?) {
        self.defaults = defaults
        guard let defaults else { return }
        for kind in NotificationClass.allCases { styles[kind] = defaults.string(forKey: Self.key(kind)).flatMap(NotificationStyle.init(rawValue:)) }
        let until = defaults.double(forKey: Self.pauseKey)
        if until > 0 { pausedUntil = Date(timeIntervalSince1970: until) }
    }
    func style(_ kind: NotificationClass) -> NotificationStyle { styles[kind] ?? kind.standard }
    func set(_ style: NotificationStyle, for kind: NotificationClass) {
        styles[kind] = style
        defaults?.set(style.rawValue, forKey: Self.key(kind))
    }
    func pause(until date: Date?) {
        pausedUntil = date
        if let date { defaults?.set(date.timeIntervalSince1970, forKey: Self.pauseKey) } else { defaults?.removeObject(forKey: Self.pauseKey) }
    }
    func isPaused(_ now: Date) -> Bool { pausedUntil.map { now < $0 } ?? false }
    func effective(_ kind: NotificationClass, now: Date) -> NotificationStyle {
        let chosen = style(kind)
        guard isPaused(now), chosen != .off else { return chosen }
        return kind == .needsYou ? .banner : .off
    }
    static func tomorrow(after now: Date, calendar: Calendar = .current) -> Date {
        let next = calendar.date(byAdding: .day, value: 1, to: calendar.startOfDay(for: now)) ?? now.addingTimeInterval(86_400)
        return calendar.date(bySettingHour: 8, minute: 0, second: 0, of: next) ?? next
    }
}

enum NotificationTarget: Codable, Equatable {
    case thread(host: String, unit: String), decision(String), machine(String), inbox
}

struct OpenNotice: Codable, Equatable {
    enum Standing { case holds, over, gone, unknown }
    var host: String
    var type: String
    var unit: String?
    var decision: String?
    var fingerprint: String?

    init(host: String, event: HostEvent) {
        self.host = host; type = event.type ?? ""; unit = event.unit
        decision = event.key.flatMap { $0.hasPrefix("decision:") ? String($0.dropFirst("decision:".count)) : nil }
        fingerprint = event.data?["fingerprint"]?.string
    }
    var isTracked: Bool { decision != nil || type == "blocked" || isEnding }
    var isEnding: Bool { ["exited", "restart_giveup"].contains(type) }
    func standing(in frame: HostStatus) -> Standing {
        let partial = frame.truncated == true
        if let decision {
            guard let rows = frame.decisions else { return .unknown }
            guard let row = rows.first(where: { $0.id == decision }) else { return partial ? .unknown : .over }
            return row.status == nil || row.status == "open" || row.isMoving || row.isDeliveryUnknown ? .holds : .over
        }
        guard type == "blocked" || isEnding, let unit, let units = frame.units else { return .unknown }
        guard let row = units.first(where: { $0.displayName == unit || $0.unit_id == unit }) else { return partial ? .unknown : isEnding ? .gone : .over }
        if isEnding { return row.isAlive ? .over : .holds }
        guard let blocked = row.blocked else { return .over }
        guard let fingerprint, let current = blocked.fingerprint else { return .holds }
        return fingerprint == current ? .holds : .over
    }
}

struct NotificationLedger: Codable, Equatable {
    var sequences: [String: Int] = [:]
    var keys: Set<String> = []
    var notices: [String: OpenNotice]? = [:]
    var groups: [String: Set<String>]? = [:]
    mutating func take(host: String, seq: Int) -> Bool {
        guard seq > (sequences[host] ?? 0) else { return false }
        sequences[host] = seq; return true
    }
    mutating func take(key: String) -> Bool { keys.insert(key).inserted }
    static func load(_ url: URL?) -> Self {
        guard let url, let data = try? Data(contentsOf: url), var ledger = try? JSONDecoder().decode(Self.self, from: data) else { return Self() }
        ledger.keys = ledger.keys.filter { $0.hasPrefix("memory:") || $0.hasPrefix("unreachable:") }
        return ledger
    }
}

struct NotificationNames {
    private struct Known { var name: String?; var id: String?; var role: String; var owner: String? }
    private var hosts: [String: [Known]] = [:]

    static func generated(_ name: String) -> Bool {
        let tail = name.split(separator: "-").last.map(String.init) ?? name
        return [6, 8, 12, 32].contains(tail.count) && tail.allSatisfy { "0123456789abcdef".contains($0) } && tail.contains(where: \.isNumber)
    }
    static func readable(_ text: String?) -> String? {
        guard let text, !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return nil }
        let words = text.split { !($0.isLetter || $0.isNumber || $0 == "-") }
        return words.contains { generated(String($0)) } ? nil : text
    }
    mutating func update(_ host: String, _ frame: HostStatus) {
        guard frame.units != nil || frame.history != nil else { return }
        let live = (frame.units ?? []).map { Known(name: $0.displayName, id: $0.unit_id, role: $0.roleName, owner: $0.ownerID) }
        hosts[host] = live + (frame.history ?? []).map { Known(name: $0.name, id: $0.unit_id, role: $0.role ?? "agent", owner: Unit(owner: $0.owner).ownerID) }
    }
    private func find(_ host: String, _ unit: String) -> Known? { hosts[host]?.first { $0.name == unit || $0.id == unit } }
    private func orchestrator(_ start: Known?) -> Known? {
        var cursor = start, seen = Set<String>()
        while let row = cursor {
            if row.role == "orchestrator" { return row }
            guard let owner = row.owner, seen.insert(owner).inserted else { return nil }
            cursor = hosts.values.lazy.compactMap { $0.first { $0.id == owner } }.first
        }
        return nil
    }
    func subject(_ host: String, _ unit: String) -> String {
        if !Self.generated(unit) { return unit }
        let row = find(host, unit), role = row?.role ?? (unit.hasPrefix("lane-") ? "lane" : "agent")
        if role == "lane", let owner = orchestrator(row)?.name, !Self.generated(owner) { return "A lane of " + owner }
        return role == "lane" ? "A lane" : role == "orchestrator" ? "An orchestrator" : "An agent"
    }
    func thread(_ host: String, _ unit: String) -> String {
        let root = orchestrator(find(host, unit))
        return "thread:" + (root?.id ?? host + ":" + (root?.name ?? unit))
    }
}
