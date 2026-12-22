import Foundation

extension KeyedDecodingContainer {
    func decodeIfPresent(_ type: DecisionAction.Type, forKey key: Key) throws -> DecisionAction? {
        guard contains(key), (try? decodeNil(forKey: key)) != true else { return nil }
        return (try? decode(type, forKey: key)) ?? DecisionAction()
    }

    func decodeIfPresent<T: Decodable>(_ type: T.Type, forKey key: Key) throws -> T? {
        try? decode(type, forKey: key)
    }
    func decodeIfPresent<T: Decodable>(_ type: [T].Type, forKey key: Key) throws -> [T]? {
        (try? decode([Lossy<T>].self, forKey: key))?.compactMap(\.value)
    }
    func decodeIfPresent(_ type: String.Type, forKey key: Key) throws -> String? { try? decode(type, forKey: key) }
    func decodeIfPresent(_ type: Bool.Type, forKey key: Key) throws -> Bool? { try? decode(type, forKey: key) }
    func decodeIfPresent(_ type: Double.Type, forKey key: Key) throws -> Double? { try? decode(type, forKey: key) }
    func decodeIfPresent(_ type: Int.Type, forKey key: Key) throws -> Int? { try? decode(type, forKey: key) }
}

private struct Lossy<T: Decodable>: Decodable {
    let value: T?
    init(from decoder: Decoder) { value = try? T(from: decoder) }
}

public struct WireError: Codable, Equatable, Sendable {
    public var kind: String?
    public var code: String?
    public var message: String?
    public var hint: String?
    public var details: WireErrorDetails?
}

public struct WireErrorDetails: Codable, Equatable, Sendable {
    public var hosts: [String: WireError]?
    public var operation_id: String?
    public var inspect: String?
    public var outcome: String?
}

public struct WireWarning: Codable, Equatable, Sendable {
    public var code: String?
    public var message: String?
    public var hint: String?
}

public enum MobileCapability: String, CaseIterable, Codable, Sendable {
    case conversationSend = "conversation-send"
    case dialogRead = "dialog-read"
    case dialogReply = "dialog-reply"
    case queueWrite = "queue-write"
    case foldersRead = "folders-read"
    case frameworkRead = "framework-read"
    case start
    case launchRead = "launch-read"
    case historyRead = "history-read", historyResume = "history-resume"
    case sessionTitle = "session-title", sessionRestart = "session-restart"
    case sessionStop = "session-stop", sessionClose = "session-close"
    case refresh, auto
    case liveSettings = "live-settings"
    case unitCommands = "unit-commands"
    case lane, search, inspect, interrupt, transcript, usage, providers
}

public struct Envelope<Payload: Codable & Sendable>: Codable, Sendable {
    public var schema: String?
    public var ok: Bool?
    public var command: String?
    public var host: String?
    public var data: Payload?
    public var error: WireError?
    public var warnings: [WireWarning]?
    public var mobile_capabilities: [MobileCapability]?
}

public struct StatusData: Codable, Equatable, Sendable {
    public var ts: Double?
    public var hosts: [HostStatus]?
}

public struct HostStatus: Codable, Equatable, Sendable {
    public var id: String?
    public var label: String?
    public var reachable: Bool?
    public var stale_s: Double?
    var metrics: HostMetrics?
    var version: String?
    var events: [HostEvent]?
    var framework: Framework?
    var moves: [UnitStatus.Move]?
    public var permissions: Permissions?
    public var capacity: Capacity?
    public var units: [UnitStatus]?
    public var history: [RecentArchive]?
    public var decisions: [Decision]?
    public var error: WireError?

    public var displayName: String { label ?? id ?? "Unknown host" }
    public var isReachable: Bool { reachable == true }
    public var acceptsWrites: Bool { isReachable && error == nil }

    func retaining(_ cached: HostStatus?) -> HostStatus {
        guard let cached, error != nil || reachable == false else { return self }
        var merged = self
        merged.label = label ?? cached.label
        merged.metrics = metrics ?? cached.metrics
        merged.version = version ?? cached.version
        merged.framework = framework ?? cached.framework
        merged.events = events ?? cached.events
        merged.moves = moves ?? cached.moves
        merged.permissions = permissions ?? cached.permissions
        merged.capacity = capacity ?? cached.capacity
        merged.units = units ?? cached.units
        merged.history = history ?? cached.history
        merged.decisions = decisions ?? cached.decisions
        return merged
    }
}

public struct Capacity: Codable, Equatable, Sendable {
    var heavy_slots, heavy_used, reserved: Int?
    public var slots: Int?
    public var used: Int?
    public var available: Int?
}

public struct Permissions: Codable, Equatable, Sendable {
    public var mode: String?
    public var label: String?
    public var read_only: Bool?
    public var policy_stale: Bool?
    public var exceeds_host: Bool?
    var matches_host: Bool?

    public var displayName: String {
        switch mode {
        case "ask": return "Asks first"
        case "auto": return "Auto-review"
        case "unattended": return "Full Access"
        default: return label ?? "Permissions unknown"
        }
    }
}

public struct UnitStatus: Codable, Equatable, Sendable {
    public var id: String?
    var queue: QueueSnapshot?
    public var unit_id: String?
    public var launch_id: String?
    public var conversation_revision: UInt64?
    public var session_id: String?
    public var started: Double?
    public var process_kind: String?
    var phase: String?
    public var interrupt_supported: Bool?
    var turn_id: String?
    var result: Completion?
    var move: Move?
    var moved_from, tier, weight: String?
    var moved_at, finished: Double?
    var move_notes: [String]?
    var exit: Int?
    var framework: Framework?
    public var dir: String?
    public var owns_worktree: Bool?
    public var since: Double?
    public var name: String?
    var title_source: String?
    public var title: String?
    public var parent: String?
    var owner: String?
    public var host: String?
    var tags: [String: String]?
    public var role: String?
    public var runtime: String?
    public var activity: String?
    public var reason: String?
    public var last_message: String?
    public var permissions: Permissions?
    public var blocked: Blocked?
    var model, provider, effort, account, model_warning, caps_reason: String?
    var ctx_tokens, ctx_window, ctx_limit: Int?
    var auto: Bool?
    var refresh: Refresh?
    var caps: Caps?

    struct Refresh: Codable, Equatable, Sendable {
        let phase: String
        let cooldown_until: UInt64?
    }
    var pending: Pending?

    struct Caps: Codable, Equatable, Sendable { let restart, refresh, auto, oneshot: Bool? }
    struct Pending: Codable, Equatable, Sendable {
        let model, provider, effort, apply, ctx_limit_source: String?
        let ctx_limit: Int?
    }

    public var displayName: String { name ?? id?.split(separator: ":").last.map(String.init) ?? "Unknown session" }
    public var visibleTitle: String {
        guard let title, !title.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return displayName }
        return title
    }
    public var summary: String? {
        [reason, last_message].compactMap { $0 }.first { !$0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }
    }
    public var roleLabel: String {
        switch role {
        case "orchestrator": "Orchestrator"
        case "lane": "Lane"
        case "agent": "Agent"
        default: role ?? "Session"
        }
    }
    public func subtitle(on host: String?) -> String {
        [roleLabel, visibleTitle == displayName ? nil : displayName, host].compactMap { $0 }.joined(separator: " · ")
    }
    public var activityLabel: String {
        switch activity {
        case "needs_you", "asked": return "Needs you"
        case "working": return "Working"
        case "idle": return "Idle"
        case "starting": return "Starting"
        case "refreshing": return "Refreshing"
        case "moving": return "Moving"
        case "frozen": return "Frozen"
        case "stopped": return "Stopped"
        case "done": return "Done"
        case "failed": return "Failed"
        case "shell": return "Shell"
        case "running": return "Running"
        default: return "Unknown"
        }
    }

    public func reference(on hostID: String) -> UnitReference? {
        if let host, host != hostID { return nil }
        guard name != nil || id != nil, id == nil || id == "\(hostID):\(displayName)" else { return nil }
        return try? UnitReference(host: hostID, unit: displayName, unitID: unit_id)
    }
}

public struct Blocked: Codable, Equatable, Sendable {
    var source: String?
    var fingerprint: String?
    public var kind: String?
    public var text: String?
    public var account: String?
    public var until: Double?
    public var since: Double?
}

public struct Asker: Codable, Equatable, Sendable {
    public var kind: String?
    public var unit: String?
    public var label: String?
    public var caller_host: String?
    public var via_unit: String?
    public var displayName: String { unit ?? label ?? "Unknown asker" }
}

public struct DecisionAction: Codable, Equatable, Sendable {
    struct Report: Codable, Equatable, Sendable {
        struct Check: Codable, Equatable, Sendable {
            var id: String?
            var level: String?
            var title: String?
            var detail: String?
            var remedy: String?
        }
        var verdict: String?
        var checks: [Check]?
    }
    var kind: String?
    var host_id: String?
    var ssh: String?
    var runs: String?
    var check: Report?
    public var summary: String?
    public var error: WireError?
}

public struct Decision: Codable, Equatable, Sendable {
    public var id: String?
    public var host: String?
    public var asker: Asker?
    public var asker_live: Bool?
    public var created: Double?
    public var age_s: Double?
    public var action: DecisionAction?
    public var status: String?
    public var question: String?
    public var recommendation: String?
    public var options: [String]?
    public var context: String?
    public var answer: String?
    public var moving_to: String?
    public var moving_from_status: String?
    public var delivery_pending: Bool?
    public var delivery_hint: String?

    public var reference: DecisionReference? {
        guard let host, let id else { return nil }
        return try? DecisionReference(host: host, decisionID: id)
    }
    public var deliveryUnknown: Bool {
        delivery_pending == true || status == "delivery_unknown" || moving_from_status == "delivery_unknown"
    }
    public var isOpen: Bool { status == "open" && !deliveryUnknown && moving_to == nil }
    public var acceptsText: Bool { isOpen && action == nil }
    public var deliveryLabel: String {
        if deliveryUnknown {
            return delivery_pending == true ? "Confirming answer…" : "Check Terminal"
        }
        return status == "moving" || moving_to != nil ? "Moving · wait for arrival" : "Unavailable"
    }
}

public struct DecisionsData: Codable, Equatable, Sendable {
    public var decisions: [Decision]?
}

public struct PeekData: Codable, Equatable, Sendable {
    public var unit: String?
    public var host: String?
    public var target: String?
    public var activity: String?
    public var lines: [String]?
    public var captured_at: Double?
}

public struct MutationData: Codable, Equatable, Sendable {
    public var host: String?
    public var unit: String?
    public var result: String?
    public var delivery: String?
    public var decision: Decision?
    public var reason: String?
}

public struct UnitReference: Hashable, Sendable, Identifiable {
    public let host: String
    public let unit: String
    public let unitID: String?
    public var id: String { "\(host):\(unitID ?? unit)" }

    public init(host: String, unit: String, unitID: String? = nil) throws {
        guard validHost(host), validTarget(unit), unitID.map(validTarget) ?? true else {
            throw MobileError(.invalidInput, "Choose a managed session.")
        }
        self.host = host
        self.unit = unit
        self.unitID = unitID
    }

    public static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.host == rhs.host && lhs.unitID == rhs.unitID && (lhs.unitID != nil || lhs.unit == rhs.unit)
    }

    public func hash(into hasher: inout Hasher) {
        hasher.combine(host)
        hasher.combine(unitID)
        if unitID == nil { hasher.combine(unit) }
    }

    func matchesPeekResponse(unit returned: String?, host source: String?) -> Bool {
        if matchesResponse(unit: returned, host: source, allowName: false) { return true }
        guard unitID == nil, source == host, let returned else { return false }
        return matches(returned, "^u-[0-9a-f]{32}$")
    }

    func matchesResponse(unit returned: String?, host source: String?, allowName: Bool) -> Bool {
        guard source == nil || source == host else { return false }
        guard let returned else { return unitID == nil }
        if returned == id || returned == (unitID ?? unit) { return true }
        return allowName && (returned == unit || returned == "\(host):\(unit)")
    }
}

private func validTarget(_ value: String) -> Bool {
    matches(value, "^[A-Za-z0-9][A-Za-z0-9_-]{0,39}$") &&
        !["all", "auto", "local", "check", "ls", "show", "wait", "resume", "cancel", "rollback", "run", "stop", "reap"].contains(value)
}

public struct DecisionReference: Hashable, Sendable, Identifiable {
    public let host: String
    public let decisionID: String
    public var id: String { "\(host):\(decisionID)" }

    public init(host: String, decisionID: String) throws {
        guard validHost(host), matches(decisionID, "^d-[0-9a-f]{12}$") else {
            throw MobileError(.invalidInput, "This decision has no valid host or ID.")
        }
        self.host = host
        self.decisionID = decisionID
    }
}

func validHost(_ value: String) -> Bool {
    matches(value, "^[a-z0-9][a-z0-9-]{0,31}$") && !["all", "auto"].contains(value)
}

private func matches(_ value: String, _ pattern: String) -> Bool {
    value.range(of: pattern, options: .regularExpression) == value.startIndex..<value.endIndex
}
