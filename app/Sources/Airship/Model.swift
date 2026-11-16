import Foundation

// Decodable mirror of `airship/v1` (docs/protocol.md, cli.md §9). Every property is optional, unknown
// keys are ignored, and a field of the wrong type decodes as missing: a newer or older CLI never
// breaks decoding, it only hides that part of the UI.

extension KeyedDecodingContainer {
    /// Synthesized `Decodable` conformances in this module resolve to this overload, so a mistyped
    /// optional field becomes `nil` instead of failing the whole frame.
    func decodeIfPresent<T: Decodable>(_ type: T.Type, forKey key: Key) throws -> T? {
        try? decode(T.self, forKey: key)
    }
    /// Arrays drop the elements that don't decode instead of failing as a whole.
    func decodeIfPresent<T: Decodable>(_ type: [T].Type, forKey key: Key) throws -> [T]? {
        (try? decode([Lossy<T>].self, forKey: key))?.compactMap(\.value)
    }
    // The standard library has concrete overloads for these, which win over the generic one.
    func decodeIfPresent(_ type: String.Type, forKey key: Key) throws -> String? { try? decode(String.self, forKey: key) }
    func decodeIfPresent(_ type: Bool.Type, forKey key: Key) throws -> Bool? { try? decode(Bool.self, forKey: key) }
    func decodeIfPresent(_ type: Double.Type, forKey key: Key) throws -> Double? { try? decode(Double.self, forKey: key) }
    func decodeIfPresent(_ type: Int.Type, forKey key: Key) throws -> Int? {
        if let i = try? decode(Int.self, forKey: key) { return i }
        // A whole number sent as 3.0 still counts.
        if let d = try? decode(Double.self, forKey: key), d == d.rounded(), abs(d) < 9e15 { return Int(d) }
        return nil
    }
}

private struct Lossy<T: Decodable>: Decodable {
    let value: T?
    init(from d: Decoder) { value = try? T(from: d) }
}

/// Any JSON value, for `data` payloads, `details` and free-form fields.
enum JSONValue: Codable, Equatable, Hashable, Sendable {
    case null, bool(Bool), number(Double), string(String), array([JSONValue]), object([String: JSONValue])

    init(from d: Decoder) throws {
        let c = try d.singleValueContainer()
        if c.decodeNil() { self = .null }
        else if let b = try? c.decode(Bool.self) { self = .bool(b) }
        else if let n = try? c.decode(Double.self) { self = .number(n) }
        else if let s = try? c.decode(String.self) { self = .string(s) }
        else if let a = try? c.decode([JSONValue].self) { self = .array(a) }
        else { self = .object(try c.decode([String: JSONValue].self)) }
    }

    func encode(to e: Encoder) throws {
        var c = e.singleValueContainer()
        switch self {
        case .null: try c.encodeNil()
        case .bool(let b): try c.encode(b)
        case .number(let n):
            if n == n.rounded(), abs(n) < 1e15 { try c.encode(Int64(n)) } else { try c.encode(n) }
        case .string(let s): try c.encode(s)
        case .array(let a): try c.encode(a)
        case .object(let o): try c.encode(o)
        }
    }

    subscript(_ key: String) -> JSONValue? {
        if case .object(let o) = self { return o[key] }
        return nil
    }

    var string: String? { if case .string(let s) = self { return s }; return nil }
    var number: Double? { if case .number(let n) = self { return n }; return nil }
    var bool: Bool? { if case .bool(let b) = self { return b }; return nil }
    var array: [JSONValue]? { if case .array(let a) = self { return a }; return nil }
    var object: [String: JSONValue]? { if case .object(let o) = self { return o }; return nil }
    var isNull: Bool { self == .null }

    /// A short human rendering (setting values, details).
    var display: String {
        switch self {
        case .null: return "—"
        case .bool(let b): return b ? "on" : "off"
        case .number(let n): return n == n.rounded() && abs(n) < 1e15 ? String(Int64(n)) : String(n)
        case .string(let s): return s
        case .array(let a): return a.map(\.display).joined(separator: ", ")
        case .object: return (try? String(decoding: JSONEncoder().encode(self), as: UTF8.self)) ?? "{…}"
        }
    }

    /// Decode a typed view of this value; `nil` when it doesn't fit.
    func decode<T: Decodable>(_ type: T.Type) -> T? {
        guard let data = try? JSONEncoder().encode(self) else { return nil }
        return try? JSONDecoder().decode(T.self, from: data)
    }
}

// MARK: Envelope

struct CLIError: Codable, Equatable, Sendable {
    var kind: String?
    var code: String?
    var message: String?
    var hint: String?
    var details: JSONValue?
}

struct CLIWarning: Codable, Equatable, Hashable, Sendable {
    var code: String?
    var message: String?
    var hint: String?
}

struct Envelope: Codable, Equatable, Sendable {
    var schema: String?
    var ok: Bool?
    var command: String?
    var host: String?
    var data: JSONValue?
    var error: CLIError?
    var warnings: [CLIWarning]?

    var succeeded: Bool { ok == true }
    var code: String? { error?.code }
    func data<T: Decodable>(as type: T.Type) -> T? { data?.decode(T.self) }

    /// A failure the app made itself (spawn failed, timeout, unreadable output).
    static func local(_ code: String, _ message: String, hint: String? = nil, command: String? = nil) -> Envelope {
        Envelope(schema: Schema.id, ok: false, command: command, host: nil, data: nil,
                 error: CLIError(kind: "internal", code: code, message: message, hint: hint, details: nil), warnings: [])
    }

    static func success(_ data: JSONValue = .object([:]), command: String? = nil) -> Envelope {
        Envelope(schema: Schema.id, ok: true, command: command, host: nil, data: data, error: nil, warnings: [])
    }
}

enum Schema {
    static let id = "airship/v1"
    /// Oldest CLI this app speaks to.
    static let minCLI = "1.0.0"

    /// Dotted-number comparison; pre-release suffixes ("1.0.0rc1", "1.0.0-dev") compare by their numbers.
    static func version(_ a: String, atLeast b: String) -> Bool {
        func parts(_ s: String) -> [Int] {
            s.split(separator: ".").map { Int($0.prefix { $0.isNumber }) ?? 0 }
        }
        let x = parts(a), y = parts(b)
        for i in 0..<max(x.count, y.count) {
            let l = i < x.count ? x[i] : 0, r = i < y.count ? y[i] : 0
            if l != r { return l > r }
        }
        return true
    }
}

// MARK: Status

struct StatusData: Codable { var ts: Double?; var hosts: [HostStatus]? }

struct HostMetrics: Codable, Equatable {
    var cpus: Int?
    var load1: Double?
    var mem_gb: Double?
    var mem_free_pct: Double?
    var disk_free_gb: Double?
    var chip: String?
    var memoryFreePercent: Double? {
        guard let value = mem_free_pct, value.isFinite, (0...100).contains(value) else { return nil }
        return value
    }
}

struct HostCapacity: Codable, Equatable {
    var slots: Int?
    var used: Int?
    var heavy_slots: Int?
    var heavy_used: Int?
    var reserved: Int?
    var accepts: [String]?
    var tags: [String]?
    var min_free_pct: Double?

    /// "2/4 · heavy 1/1"
    var label: String? {
        guard let slots else { return nil }
        var s = "\(used ?? 0)/\(slots)"
        if let hs = heavy_slots, hs > 0 { s += " · heavy \(heavy_used ?? 0)/\(hs)" }
        return s
    }
}

struct HostPermissions: Codable, Equatable {
    var mode: String?
    var label: String?
    var changed_at: Double?
    var changed_by: String?
    var previous: String?
    var policy_stale: Bool?
    var supported: [String: [String]]?
    var degraded: [String: String]?
    /// `host show` only: the exact flags per runtime per mode.
    var flags: [String: [String: [String]]]?
}

struct TmuxServer: Codable, Equatable {
    var socket: String?
    var running: Bool?
    var pid: Int?
    var hosted_by: String?
    var service: String?
    var rehost_pending: Bool?
}

struct TmuxWatched: Codable, Equatable { var name: String?; var socket: String?; var running: Bool?; var panes: Int? }

struct HostTmux: Codable, Equatable {
    var version: String?
    var server: TmuxServer?
    var watched: [TmuxWatched]?
    var truncated: Bool?
}

struct Chip: Codable, Equatable, Hashable {
    var text: String?
    var tone: String?
    var url: String?
    var hint: String?
}

struct FrameworkStatus: Codable, Equatable {
    var identity: String?
    var chips: [Chip]?
    var errors: [JSONValue]?
    var warnings: [JSONValue]?
    var stale_s: Double?

    /// Warning codes, whether the host sent strings or `{code, message}` objects.
    var warningCodes: [String] {
        (warnings ?? []).compactMap { $0.string ?? $0["code"]?.string }
    }
    func warningMessage(_ code: String) -> String? {
        (warnings ?? []).first { ($0.string ?? $0["code"]?.string) == code }?["message"]?.string
    }
}

struct BriefError: Codable, Equatable { var code: String?; var message: String?; var hint: String?; var kind: String?; var details: JSONValue?; var reachable: Bool? }

struct HostStatus: Codable, Equatable {
    var usage: HostUsage?
    var id: String?
    var label: String?
    var reachable: Bool?
    var stale_s: Double?
    var ts: Double?
    var version: String?
    var os: String?
    var metrics: HostMetrics?
    var capacity: HostCapacity?
    var permissions: HostPermissions?
    var tmux: HostTmux?
    var units: [Unit]?
    var other: [OtherPane]?
    var decisions: [Decision]?
    var history: [HistoryEntry]?
    var moves: [MoveRecord]?
    var events: [HostEvent]?
    var framework: FrameworkStatus?
    var roster_at: Double?
    var config_stale: Bool?
    var truncated: Bool?
    var error: BriefError?
}

struct UnitCaps: Codable, Equatable { var refresh: Bool?; var inbox: Bool?; var restart: Bool?; var oneshot: Bool? }

struct UnitPermissions: Codable, Equatable {
    var mode: String?
    var source: String?
    var matches_host: Bool?
    var exceeds_host: Bool?
    var pending: JSONValue?
    var degraded: JSONValue?
}

struct UnitFramework: Codable, Equatable { var chips: [Chip]? }

struct RefreshState: Codable, Equatable { var phase: String?; var cooldown_until: Double? }

struct Blocked: Codable, Equatable {
    var kind: String?
    var text: String?
    var options: [String]?
    var fingerprint: String?
    var since: Double?
    var source: String?
    var until: Double?
    var account: String?

    var kindLabel: String {
        switch kind {
        case "permission": return "Permission"
        case "question": return "Question"
        case "trust": return "Trust folder"
        case "login": return "Login"
        case "bypass_confirm": return "Bypass confirmation"
        case "picker": return "Choose conversation"
        default: return "Dialog"
        }
    }
    func recoveryTitle(runtime: String, host: String) -> String {
        switch kind {
        case "login": return "\(runtime) isn't signed in on \(host)"
        case "trust": return "\(runtime) needs folder approval on \(host)"
        case "bypass_confirm": return "\(runtime) needs permission confirmation"
        case "picker": return "Choose a conversation in \(runtime)"
        case "permission", "question": return text ?? "Choose an option to continue"
        default: return "\(runtime) needs attention on \(host)"
        }
    }
    var recoveryHint: String? {
        switch kind {
        case "login": return "Sign in on this machine, then restart the session to resume the same conversation."
        case "trust": return "Open Terminal and review the folder before continuing."
        case "bypass_confirm": return "Review the permission choices below, or continue in Terminal."
        case "picker": return "Open Terminal to select the conversation to resume."
        case "permission", "question": return nil
        default: return "Open Terminal to review the problem and continue."
        }
    }
    /// Login uses account recovery; trust and pickers continue in Terminal, without numbered answers.
    var terminalOnly: Bool { kind == "login" || kind == "trust" || kind == "picker" }
}

struct MoveInfo: Codable, Equatable {
    var id: String?
    var role: String?
    var phase: String?
    var peer: String?
    var state: String?
    var outcome: String?
    var failed_phase: String?
    var error: String?
    var hint: String?
    var warnings: [String]?
    var since: Double?
    var self_heal_at: Double?

    var isActive: Bool { state == nil || state == "active" }
    var isTerminal: Bool { ["rolled_back", "frozen", "release_pending"].contains(state ?? "") }
}

struct ConversationBinding: Codable, Equatable {
    var unitID: String?
    var launchID: String?
    var revision: UInt64?

    var identity: String { [unitID ?? "", launchID ?? "", revision.map(String.init) ?? ""].joined(separator: "|") }
    var sendArguments: [String] {
        guard unitID != nil else { return [] }
        return (launchID.map { ["--launch-id", $0] } ?? []) + (revision.map { ["--conversation-revision", String($0)] } ?? [])
    }
    func sameConversation(as other: Self) -> Bool { unitID == other.unitID && revision == other.revision }
    func isEarlierConversation(than other: Self) -> Bool {
        guard let unitID, unitID == other.unitID, let revision, let current = other.revision else { return false }
        return revision < current
    }
    func blocksInput(_ message: QueuedMessage) -> Bool {
        message.status == "delivery_unknown" && !Self(unitID: unitID, revision: message.conversation_revision).isEarlierConversation(than: self)
    }
}

struct Unit: Codable, Equatable, Identifiable {
    var id: String?
    var name: String?
    var host: String?
    var role: String?
    var kind: String?
    var result: JSONValue?
    var caps: UnitCaps?
    var runtime: String?
    var server: String?
    var target: String?
    var pane_id: String?
    var origin: String?
    var activity: String?
    var reason: String?
    var since: Double?
    var blocked: Blocked?
    var last_message: String?
    var owns_worktree: Bool?
    var session_id: String?
    var model: String?
    var provider: String?
    var model_source: String?
    var model_warning: String?
    var effort: String?
    var tier: String?
    var weight: String?
    var ctx_tokens: Int?
    var ctx_window: Int?
    var ctx_limit: Int?
    var ctx_limit_source: String?
    var permissions: UnitPermissions?
    var pending: JSONValue?
    var auto: Bool?
    var parent: String?
    var dir: String?
    var started: Double?
    var framework: UnitFramework?
    var refresh: RefreshState?
    var move: MoveInfo?
    var moved_from: String?
    var moved_at: Double?
    var move_notes: [String]?
    var on_move: String?
    var queue: MessageQueue?
    var attachment_support: AttachmentSupport?
    var interrupt_supported: Bool?
    var unit_id: String?
    var launch_id: String?
    var conversation_revision: UInt64?
    var account: String?
    var conversationBinding: ConversationBinding { ConversationBinding(unitID: unit_id, launchID: launch_id, revision: conversation_revision) }
    var commandTarget: String { unit_id ?? displayName }

    var displayName: String { name ?? id?.split(separator: ":").last.map(String.init) ?? "?" }
    var roleName: String { role ?? "agent" }
    var isAlive: Bool { !["stopped", "done", "failed", "moving"].contains(activity ?? "") }
    var isLeased: Bool { move?.isActive == true && move != nil }
    var isDraggable: Bool { isAlive && !isLeased && on_move != "refuse" }
    var hasPending: Bool { pending.map { !$0.isNull && $0 != .object([:]) } ?? false }
}

struct Adoptable: Codable, Equatable { var in_place: Bool?; var reparent: Bool?; var reason: String? }

struct OtherPane: Codable, Equatable, Identifiable {
    var id: String?
    var server: String?
    var target: String?
    var session: String?
    var window: Int?
    var pane_id: String?
    var name: String?
    var command: String?
    var cwd: String?
    var runtime: String?
    var session_id: String?
    var activity: String?
    var activity_reason: String?
    var activity_since: Double?
    var last_line: String?
    var blocked: Blocked?
    var permissions: UnitPermissions?
    var adoptable: Adoptable?

    /// `<server>:<pane>`, the id the CLI's pane targets take.
    var paneRef: String { id ?? "\(server ?? "default"):\(pane_id ?? "")" }
    var title: String { [session, target].compactMap { $0 }.first ?? paneRef }
    var statusLabel: String {
        if blocked != nil || activity == "needs_you" || activity == "asked" { return "Waiting for input" }
        if runtime == nil && activity == "shell" { return "Idle shell" }
        if runtime != nil && (activity == "working" || activity == "running") { return "Running agent" }
        return Activity(rawValue: activity ?? "")?.title ?? "Unknown"
    }
}

struct Asker: Codable, Equatable {
    var kind: String?
    var unit: String?
    var label: String?
    var caller_host: String?
    var via_unit: String?
}

struct HostAction: Codable, Equatable {
    var kind: String?
    var host_id: String?
    var ssh: String?
    var check: CheckReport?
    var error: CLIError?
}

struct Decision: Codable, Equatable, Identifiable {
    var id: String?
    var host: String?
    var asker: Asker?
    var created: Double?
    var status: String?
    var moving_from_status: String?
    var moving_to: String?
    var question: String?
    var recommendation: String?
    var options: [String]?
    var context: String?
    var answer: String?
    var delivery_hint: String?
    var delivery_pending: Bool?
    var asker_live: Bool?
    var age_s: Double?
    var action: HostAction?

    var isMoving: Bool { status == "moving" }
    var isDeliveryUnknown: Bool { status == "delivery_unknown" || (isMoving && moving_from_status == "delivery_unknown") }
    func isRecommended(_ option: String) -> Bool {
        guard let recommendation else { return false }
        let r = recommendation.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        let o = option.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        return !r.isEmpty && !o.isEmpty && (r.hasPrefix(o) || o.hasPrefix(r))
    }
}

struct HistoryEntry: Codable, Equatable, Identifiable {
    var id: String?
    var host: String?
    var name: String?
    var role: String?
    var runtime: String?
    var cwd: String?
    var session_id: String?
    var started: Double?
    var closed: Double?
    var exit: Int?
    var last_line: String?
    var model: String?
    var provider: String?
    var origin: String?
    var moved_to: String?
    var resumable: Bool?

    var isResumable: Bool { resumable ?? true }
    var failed: Bool { (exit ?? 0) != 0 }
}

struct MoveRecord: Codable, Equatable, Identifiable {
    var id: String?
    var unit: String?
    var from: String?
    var to: String?
    var phase: String?
    var state: String?
    var outcome: String?
    var failed_phase: String?
    var error: String?
    var started: Double?
    var updated: Double?
    var hint: String?
    var self_heal_at: Double?
    var unit_id: String?

    var isTerminal: Bool { ["rolled_back", "frozen", "release_pending"].contains(state ?? "") }
}

struct HostEvent: Codable, Equatable {
    var seq: Int?
    var ts: Double?
    var host: String?
    var type: String?
    var level: String?
    var unit: String?
    var title: String?
    var body: String?
    var key: String?
    var data: JSONValue?
}

struct Check: Codable, Equatable, Hashable {
    var id: String?
    var area: String?
    var level: String?
    var status: String?
    var title: String?
    var message: String?
    var detail: String?
    var remedy: String?
    var command: [String]?
    var operator_only: Bool?
    var leavable: Bool?

    /// `level`, or a framework hook's `status`.
    var grade: String { (level ?? status ?? "info").lowercased() }
    var heading: String { title ?? message ?? id ?? "" }
}

// MARK: On-demand reads

struct InventoryHost: Codable, Equatable, Identifiable {
    var id: String?
    var label: String?
    var ssh: String?
    var local: Bool?
    var slots: Int?
    var heavy_slots: Int?
    var accepts: [String]?
    var tags: [String]?
    var permissions: HostPermissions?
    var evacuate_target: Bool?
    var isLocal: Bool { local == true }
}
struct HostList: Codable { var hosts: [InventoryHost]? }

struct VersionInfo: Codable { var version: String?; var schema: String?; var platform: String? }

struct CheckReport: Codable, Equatable { var verdict: String?; var checks: [Check]? }

struct RoleRef: Codable, Equatable { var type: String?; var pattern: String?; var help: String? }
struct RoleFlag: Codable, Equatable { var name: String?; var type: String?; var help: String? }

struct Role: Codable, Equatable {
    var name: String?
    var kind: String?
    var summary: String?
    var ref: RoleRef?
    var flags: [RoleFlag]?
    var default_tier: String?
    var weight: String?
    var runtime: String?
    var requires_unattended: String?
    var name_template: String?

    /// Whether `value` is a valid ref for this role (no pattern accepts anything non-empty).
    func accepts(ref value: String) -> Bool {
        let v = value.trimmingCharacters(in: .whitespaces)
        guard !v.isEmpty else { return false }
        guard let p = ref?.pattern, let re = try? NSRegularExpression(pattern: p) else { return true }
        let range = NSRange(v.startIndex..., in: v)
        return re.firstMatch(in: v, range: range)?.range == range
    }
}

struct PerRuntime: Codable, Equatable { var claude: String?; var codex: String? }

struct Tier: Codable, Equatable { var name: String?; var use: String?; var effort: PerRuntime?; var model: PerRuntime? }

struct FrameworkSetting: Codable, Equatable {
    var key: String?
    var type: String?
    var `default`: JSONValue?
    var value: JSONValue?
    var `enum`: [String]?
    var description: String?
}

struct FrameworkDescribe: Codable, Equatable {
    var identity: String?
    var source: String?
    var roles: [Role]?
    var tiers: [Tier]?
    var settings: [FrameworkSetting]?
    var warnings: [JSONValue]?

    var laneRoles: [Role] { (roles ?? []).filter { ($0.kind ?? "lane") == "lane" } }
    var name: String { identity.map { String($0.prefix { $0 != "@" }) } ?? "none" }
}

struct FrameworkEntry: Codable, Equatable { var name: String?; var version: String?; var source: String?; var active: Bool? }
struct FrameworkList: Codable { var active: String?; var frameworks: [FrameworkEntry]? }

struct ModelEntry: Codable, Equatable, Identifiable {
    var provider: String?
    var provider_name: String?
    var id: String?
    var label: String?
    var window: Int?
    var window_source: String?
    var compact_pct: Double?
    var efforts: [String]?
    var default_effort: String?
    var hidden: Bool?
    var priority: Int?
    var sources: [String]?
}

struct RuntimeRoster: Codable, Equatable {
    var installed: Bool?
    var version: String?
    var logged_in: Bool?
    var default_model: String?
    var default_source: String?
    var models: [ModelEntry]?
}

struct HostRoster: Codable, Equatable { var id: String?; var runtimes: [String: RuntimeRoster]? }
struct ModelsList: Codable { var hosts: [HostRoster]? }

struct DefaultRow: Codable, Equatable {
    var model: String?
    var provider: String?
    var effort: String?
    var ctx_window: Int?
    var ctx_limit: Int?
    var sources: [String: String]?
}

struct ModelsDefaults: Codable, Equatable {
    var host: String?
    var role_runtimes: [String: String]?
    var runtimes: [String: [String: DefaultRow]]?

    func row(_ runtime: String, _ role: String) -> DefaultRow? {
        runtimes?[runtime]?[role] ?? runtimes?[runtime]?["default"]
    }
}

struct HostCheck: Codable, Equatable { var verdict: String?; var headline: String?; var lands_at: String?; var checks: [Check]? }

struct MoveCheckAll: Codable {
    var unit: String?
    var from: String?
    var source: CheckReport?
    var hosts: [String: HostCheck]?
}

struct PathWhy: Codable, Equatable, Hashable { var path: String?; var why: String? }

struct CarryCounts: Codable, Equatable {
    var commits: Int?; var staged: Int?; var unstaged: Int?; var untracked: Int?; var ignored: Int?
    var mb: Double?
    var ignored_examples: [String]?
}

struct MovePlan: Codable, Equatable {
    struct Session: Codable, Equatable { var runtime: String?; var strategy: String?; var id: String?; var bytes: Int? }
    struct Workspace: Codable, Equatable {
        var mode: String?; var branch: String?; var lands_at: String?; var repo: String?
        var history: String?; var history_mb: Double?
        var missing: Bool?; var explicit: Bool?
        var carry: CarryCounts?
        var not_carried: [PathWhy]?
        var left_behind: [PathWhy]?
    }
    struct ModelPick: Codable, Equatable { var value: String?; var source: String?; var changed: Bool? }
    struct Perms: Codable, Equatable { var source: String?; var dest: String? }
    var session: Session?
    var workspace: Workspace?
    var deps: [String]?
    var stops: [String]?
    var waits_for: [String]?
    var model: ModelPick?
    var permissions: Perms?
    var decisions: Int?
    var estimated_seconds: Int?
}

struct MoveReport: Codable, Equatable {
    var verdict: String?
    var unit: String?
    var from: String?
    var to: String?
    var when: String?
    var plan: MovePlan?
    var checks: [Check]?
}

struct MoveShow: Codable, Equatable {
    struct Event: Codable, Equatable { var ts: Double?; var host: String?; var phase: String?; var status: String?; var msg: String? }
    struct Phase: Codable, Equatable { var name: String?; var ms: Int? }
    struct Recovery: Codable, Equatable { var label: String?; var command: JSONValue? }
    var id: String?
    var events: [Event]?
    var phases: [Phase]?
    var recovery: [Recovery]?
}

struct EvacuatePlan: Codable, Equatable {
    struct Item: Codable, Equatable { var unit: String?; var to: String?; var reason: String? }
    var plan: [Item]?
    var units: [Item]?
    var items: [Item] { plan ?? units ?? [] }
}

struct HostShow: Codable, Equatable {
    var permissions: HostPermissions?
    var affected_units: [String]?
    var version: String?
    var reachable: Bool?
}

struct PermissionPlan: Codable, Equatable {
    struct Skip: Codable, Equatable { var unit: String?; var reason: String? }
    var host: String?
    var from: String?
    var to: String?
    var apply: String?
    var affected_units: [String]?
    var will_restart: [String]?
    var unchanged: [String]?
    var skipped: [Skip]?
    var undo: String?
    var policy_stale: Bool?
}

struct UsageWindow: Codable, Equatable {
    var id: String?
    var used_percent: Double?
    var reported_used_percent: Double?
    var window_minutes: Double?
    var resets_at: Double?
    var observed_at: Double?
    var freshness: String?
    var state: String?

    var label: String {
        guard let window_minutes, window_minutes > 0 else { return "Limit" }
        let minutes = Int(window_minutes)
        switch minutes {
        case 10080: return "Weekly"
        case 1440: return "Daily"
        case _ where minutes % 1440 == 0: return "\(minutes / 1440)-day"
        case _ where minutes % 60 == 0: return "\(minutes / 60)-hour"
        default: return "\(minutes)-minute"
        }
    }

    func currentPercent(at date: Date) -> Double? {
        guard state != "reset_passed", freshness == "fresh",
              let observed_at, date.timeIntervalSince1970 - observed_at <= 900,
              observed_at <= date.timeIntervalSince1970 + 60,
              resets_at.map({ $0 > date.timeIntervalSince1970 }) ?? true,
              let used_percent, used_percent.isFinite, (0...100).contains(used_percent) else { return nil }
        return used_percent
    }
}

struct UsageAccount: Codable, Equatable {
    var runtime: String?
    var account: String?
    var plan: String?
    var observed_at: Double?
    var windows: [UsageWindow]?
    var source: String?
}

struct UsageUnit: Codable, Equatable {
    var unit: String?
    var runtime: String?
    var session_id: String?
    var tokens: Int?
    var observed_at: Double?
}

struct HostUsage: Codable, Equatable {
    var id: String?
    var accounts: [UsageAccount]?
    var units: [UsageUnit]?
    var tokens: Int?
    var tokens_complete: Bool?
    var scope: String?
    var observed_at: Double?
}

struct UsageData: Codable { var hosts: [HostUsage]? }

struct ProviderRecord: Codable, Identifiable {
    var id: String?
    var name: String?
    var base_url: String?
    var wire_api: String?
    var key_present: Bool?
    var models: [ModelEntry]?
}
struct ProvidersList: Codable { var providers: [ProviderRecord]? }
struct ProviderModels: Codable { var models: [ModelEntry]? }

struct ConversationControlReceipt: Codable, Equatable {
    var kind: String
    var session_id: String
    var conversation_revision: UInt64

    func follows(session: String?, revision: UInt64?) -> Bool {
        guard kind == "clear", !session_id.isEmpty, let session, !session.isEmpty, session != session_id,
              let revision, revision < UInt64.max else { return false }
        return conversation_revision == revision + 1
    }
}

struct QueuedMessage: Codable, Equatable, Identifiable {
    var error: CLIError?
    var attachments: [ChatAttachment]?
    var id: String
    var text: String = ""
    var status: String = "pending"
    var created: Double?
    var delivered_at: Double?
    var session_id: String?
    var operation: String?
    var native_event_id: String?
    var conversation_revision: UInt64?
    var draft: Bool?
    var control_receipt: JSONValue?
}
struct MessageQueue: Codable, Equatable {
    var revision: Int? = 0
    var messages: [QueuedMessage]? = []
}

extension QueuedMessage {
    var controlReceipt: ConversationControlReceipt? {
        guard status == "delivered", draft != true, native_event_id == nil, !id.isEmpty,
              let operation, !operation.isEmpty,
              let receipt = control_receipt?.decode(ConversationControlReceipt.self),
              receipt.follows(session: session_id, revision: conversation_revision) else { return nil }
        return receipt
    }
    var notAttemptedID: String? {
        guard error?.kind == "not_ready", error?.code == "busy", error?.details?["input_outcome"]?.string == "not_attempted",
              let attempt = error?.details?["attempt_id"]?.string, !attempt.isEmpty else { return nil }
        return attempt
    }
    var deliveryLabel: String {
        if control_receipt != nil { return controlReceipt == nil ? "Check delivery" : "Conversation cleared" }
        return switch status {
        case "delivered": draft == true ? "Placed in Terminal · press Return there" : "Delivered"
        case "delivering": "Sending…"
        case "delivery_unknown": "Check Terminal"
        case "pending": "Pending"
        default: "Unavailable"
        }
    }
    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = (try? c.decodeIfPresent(String.self, forKey: .id)) ?? ""
        text = (try? c.decodeIfPresent(String.self, forKey: .text)) ?? ""
        status = (try? c.decodeIfPresent(String.self, forKey: .status)) ?? ""
        created = try? c.decodeIfPresent(Double.self, forKey: .created)
        delivered_at = try? c.decodeIfPresent(Double.self, forKey: .delivered_at)
        session_id = try? c.decodeIfPresent(String.self, forKey: .session_id)
        operation = try? c.decodeIfPresent(String.self, forKey: .operation)
        native_event_id = try? c.decodeIfPresent(String.self, forKey: .native_event_id)
        conversation_revision = try? c.decodeIfPresent(UInt64.self, forKey: .conversation_revision)
        draft = try? c.decodeIfPresent(Bool.self, forKey: .draft)
        control_receipt = try c.decodeIfPresent(JSONValue.self, forKey: .control_receipt)
        attachments = try? c.decodeIfPresent([ChatAttachment].self, forKey: .attachments)
        error = try? c.decodeIfPresent(CLIError.self, forKey: .error)
    }
}

extension MessageQueue {
    func acknowledgedIDs(known: Set<String>, nativeEventIDs: Set<String>, session: String?, conversationRevision: UInt64? = nil) -> Set<String> {
        let records = messages ?? []
        guard !records.isEmpty else { return known }
        let matched = records.filter { message in
            if message.control_receipt != nil {
                guard let receipt = message.controlReceipt, let conversationRevision else { return false }
                return (session == message.session_id && conversationRevision == message.conversation_revision)
                    || (session == receipt.session_id && conversationRevision == receipt.conversation_revision)
            }
            guard message.status == "delivered", message.draft != true, let event = message.native_event_id, message.session_id == session, session != nil else { return false }
            return nativeEventIDs.contains(event)
        }.map(\.id)
        return known.intersection(Set(records.filter { $0.draft != true }.map(\.id))).union(matched)
    }
}

/// CLI descriptors contain paths on the unit host, never paths to open directly on this Mac.
struct ChatAttachment: Codable, Equatable, Sendable, Identifiable {
    var name: String?
    var host_path: String?
    var size: Int?
    var kind: String?
    var delivery: String?
    var host: String?
    var line_start: Int?
    var line_end: Int?
    var id: String { host_path ?? name ?? "attachment" }
    var sizeLabel: String { ByteCountFormatter.string(fromByteCount: Int64(size ?? 0), countStyle: .file) }
}
struct DraftAttachment: Codable, Equatable, Identifiable, Sendable {
    var id = UUID().uuidString
    var path: String
    var name: String
    var size: Int
    var kind: String
    var thumbnail: Data?
    var lineStart: Int?
    var lineEnd: Int?
    var lines: String { lineStart.map { "\($0):\(lineEnd ?? $0)" } ?? "" }
    var arguments: [String] {
        lineStart == nil ? ["--attach", path] : ["--attach-range", "\(path):\(lines)"]
    }
    var descriptor: ChatAttachment { ChatAttachment(name: name, host_path: path, size: size, kind: kind, line_start: lineStart, line_end: lineEnd) }
}

struct AttachmentSupport: Codable, Equatable {
    var files: Bool?
    var images: Bool?
    var delivery: String?
}
