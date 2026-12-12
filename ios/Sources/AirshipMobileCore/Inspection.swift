import Foundation
import Observation

struct HostMetrics: Codable, Equatable, Sendable { var mem_free_pct, disk_free_gb: Double? }
struct Framework: Codable, Equatable, Sendable {
    struct Chip: Codable, Equatable, Sendable { var text: String? }
    var identity: String?
    var chips: [Chip]?
}
struct HostEvent: Codable, Equatable, Sendable {
    var seq: Int?
    var host, type, level, title, unit, key: String?
    var ts: Double?
}
extension UnitStatus {
    struct Move: Codable, Equatable, Sendable {
        var id, unit, unit_id, role, state, phase, from, to, peer, failed_phase, hint, wait_reason: String?
    }
    struct Completion: Codable, Equatable, Sendable {
        var status, summary: String?
        var links, commits, blocked, assumed, denied: [String]?
    }
}

struct LaneRead: Codable, Sendable {
    let unit_id, launch_id: String
    let result: UnitStatus.Completion?
    let exit: Int?
    let finished: Double?
}

public struct InspectionField: Equatable, Sendable {
    public let label, value: String
    public let copy: Bool
    public let url: URL?
    public let session: UnitReference?

    init(_ label: String, _ value: String?, copy: Bool = false, url: URL? = nil, session: UnitReference? = nil) {
        self.label = label
        let text = value.flatMap { $0.isEmpty ? nil : $0 }
        self.value = text ?? "Unavailable"
        self.copy = copy && text != nil
        self.url = url
        self.session = session
    }
}

public struct InspectionSection: Sendable {
    public let title: String
    public let fields: [InspectionField]
    init(_ title: String, _ fields: [InspectionField]) { self.title = title; self.fields = fields }
}

@Observable @MainActor
public final class Inspection: Identifiable {
    public nonisolated let id = UUID()
    private let store: MobileStore
    private let generation: UUID
    private let source: ConversationReference?
    private let hostID: String
    private var snapshot: (date: Date?, host: HostStatus)?
    private var lane: LaneRead?
    public private(set) var failure: String?

    public init(store: MobileStore, host: String, session: ConversationReference? = nil) {
        self.store = store
        generation = store.generation
        hostID = host
        source = session
    }

    private var host: HostStatus? {
        guard store.generation == generation, let current = store.host(hostID) else { return nil }
        if let snapshot, snapshot.date == store.lastUpdated, store.capabilities.contains(.inspect) { return snapshot.host }
        return current
    }
    private var unit: UnitStatus? {
        guard let source, source.target.host == hostID, store.conversation(for: source.target) == source else { return nil }
        guard host != nil else { return nil }
        if snapshot?.date == store.lastUpdated, let snapshot, store.capabilities.contains(.inspect) {
            guard let row = SessionDirectory([snapshot.host]).unit(source.target),
                  ConversationReference(source.target, status: row) == source else { return nil }
            return row
        }
        return store.unit(source.target)
    }
    public var title: String { unit?.visibleTitle ?? host?.displayName ?? "Details" }
    public var health: String {
        guard let host else { return "Host unavailable" }
        if store.phase != .online { return "Last known · " + store.phase.label }
        if !host.isReachable { return "Last known · Unreachable" }
        if host.error != nil { return "Last known · Reachable with error" }
        if (host.stale_s ?? 0) > 0 { return "Last known · Stale" }
        return "Reachable"
    }
    public var diagnostic: String {
        guard host != nil else { return "Host unavailable" }
        var parts = ["Airship", health]
        if validHost(hostID) { parts.append(hostID) }
        if let source, source.hasManagedID { parts.append(source.target.id) }
        if let code = host?.error?.code, code.range(of: #"^[a-z_]{1,48}$"#, options: .regularExpression) != nil {
            parts.append(code)
        }
        if let failure { parts.append(failure) }
        return store.client?.redacted(parts.joined(separator: " · ")) ?? "Disconnected"
    }

    public var loading: Bool { store.reads.loading.contains(.inspection(id)) }
    public var readsLane: Bool {
        guard let unit, let source, source.hasManagedID, source.launchID != nil, host?.acceptsWrites == true,
              (host?.stale_s ?? 0) <= 0 else { return false }
        return unit.isCommand || unit.role == "lane" || unit.process_kind == "runner"
    }
    public var canRetry: Bool {
        host != nil && validHost(hostID) && store.availability(of: .inspect) == .available &&
            (source == nil || unit != nil)
    }

    public func retry() async {
        guard canRetry, !loading, !Task.isCancelled, let client = store.client else { return }
        let fetchLane = readsLane
        let date = store.lastUpdated
        let ticket = store.reads.start(host: hostID, kind: .inspection, request: .inspection(id)) { [weak self] in
            guard let self else { return }
            do {
                if fetchLane, let source {
                    let reply = try await client.request(.laneResult(source.target))
                    guard reply.partial == nil, reply.value.unit_id == source.target.unitID,
                          reply.value.launch_id == source.launchID else { throw MobileError(.invalidResponse, "Lane changed") }
                    guard canRetry, readsLane, !Task.isCancelled else { return }
                    lane = reply.value
                } else {
                    let reply = try await client.request(.hostStatus(hostID))
                    guard let rows = reply.value.hosts, rows.count == 1, let row = rows.first,
                          row.id == hostID else { throw MobileError(.invalidResponse, "Host unavailable") }
                    guard canRetry, date == store.lastUpdated, !Task.isCancelled else { return }
                    snapshot = (date, row)
                }
                failure = nil
            } catch {
                if !Task.isCancelled { failure = fetchLane ? "Lane result unavailable" : "Host refresh failed" }
            }
        }
        if let ticket { await store.reads.wait(for: ticket) }
        else { failure = "Other reads in progress" }
    }

    public func close() { store.reads.cancel(host: hostID, kind: .inspection, request: .inspection(id)) }
}

extension Inspection {
    private typealias Field = InspectionField

    public var sections: [InspectionSection] {
        guard let host else { return [] }
        if source != nil {
            guard let unit else { return [.init("Session changed", [.init("Details", nil)])] }
            return sessionSections(unit, host)
        }
        let c = host.capacity
        var sections = [InspectionSection("Machine", [
            Field("Host ID", hostID, copy: true), Field("Version", host.version),
            Field("Error", host.error?.code), Field("Snapshot age", host.stale_s.map { "\($0.formatted()) s" }),
            Field("Memory free", host.metrics?.mem_free_pct.map { "\($0.formatted())%" }),
            Field("Disk free", host.metrics?.disk_free_gb.map { "\($0.formatted()) GB" }),
            Field("Slots used", slots(c?.used, c?.slots)), Field("Heavy slots used", slots(c?.heavy_used, c?.heavy_slots)),
            Field("Available", c?.available.map(String.init)), Field("Reserved", c?.reserved.map(String.init)),
            Field("Permissions", host.permissions?.displayName), Field("Policy", drift(host.permissions))
        ])]
        if let framework = framework(host.framework) { sections.append(framework) }
        var sessions = [Field]()
        for row in (host.units ?? []).prefix(100) {
            guard let target = row.reference(on: hostID), store.unit(target) != nil else { continue }
            sessions.append(Field(row.activityLabel, row.visibleTitle, session: target))
        }
        if !sessions.isEmpty { sections.append(.init("Sessions", sessions)) }
        for move in (host.moves ?? []).prefix(16) { sections.append(movement(move)) }
        let events = (host.events ?? []).suffix(20).reversed().compactMap { event -> Field? in
            guard event.host == nil || event.host == hostID else { return nil }
            let target = event.unit.flatMap { store.directory.session(named: $0, on: hostID) }
            let label = [event.level, event.unit, timestamp(event.ts)].compactMap { $0 }.joined(separator: " · ")
            return Field(label.isEmpty ? "Event" : label, clean(event.title ?? event.type), session: target)
        }
        sections.append(.init("Recent events", events.isEmpty ? [Field("Events", host.events == nil ? nil : "None")] : events))
        return sections
    }

    private func slots(_ used: Int?, _ total: Int?) -> String? {
        guard let used, let total else { return nil }
        return "\(used) of \(total)"
    }
    private func drift(_ p: Permissions?) -> String? {
        if p?.exceeds_host == true { return "Exceeds host permissions" }
        if p?.matches_host == false { return "Differs from host" }
        if p?.policy_stale == true { return "Stale · Review on Mac" }
        if p?.matches_host == true || p?.policy_stale == false { return "Current" }
        return nil
    }
    private func timestamp(_ raw: Double?) -> String? {
        let value = seconds(raw)
        guard (1...253402300799).contains(value) else { return nil }
        return Date(timeIntervalSince1970: value).formatted()
    }
    private func framework(_ info: Framework?) -> InspectionSection? {
        let fields = (info?.chips ?? []).prefix(16).compactMap { chip in clean(chip.text).map { Field("Chip", $0) } }
        return fields.isEmpty ? nil : .init(info?.identity ?? "Framework", fields)
    }
    private func movement(_ move: UnitStatus.Move) -> InspectionSection {
        let destination = move.to ?? (move.role == "source" ? move.peer : move.role == "destination" ? hostID : nil)
        var fields = [
            Field("Session", move.unit ?? unit?.displayName), Field("Move ID", move.id, copy: true), Field("State", move.state), Field("Phase", move.phase),
            Field("From", move.from ?? (move.role == "source" ? hostID : move.peer)),
            Field("Destination", destination)
        ]
        if let phase = move.failed_phase { fields.append(Field("Failed phase", phase)) }
        if let reason = clean(move.wait_reason) { fields.append(Field("Waiting for", reason)) }
        fields.append(Field("Recovery", clean(move.hint) ?? "Inspect and recover moves on Mac."))
        return .init("Move", fields)
    }
    private func sessionSections(_ unit: UnitStatus, _ host: HostStatus) -> [InspectionSection] {
        let policy = unit.permissions
        var sections = [InspectionSection(unit.roleLabel, [
            Field("Host", host.displayName), Field("Name", unit.displayName, copy: true), Field("State", unit.activityLabel),
            Field("Unit ID", unit.unit_id, copy: true), Field("Session ID", unit.session_id, copy: true),
            Field("Launch ID", unit.launch_id, copy: true), Field("Folder", unit.dir, copy: true),
            Field("Started", timestamp(unit.started)), Field("Parent", unit.parent), Field("Runtime", unit.runtime),
            Field("Model", unit.model), Field("Provider", unit.provider), Field("Effort", unit.effort),
            Field("Account", unit.account), Field("Tier", unit.tier), Field("Weight", unit.weight),
            Field("Context used", slots(unit.ctx_tokens, unit.ctx_window)), Field("Permissions", policy?.displayName),
            Field("Policy", drift(policy))
        ])]
        if let framework = framework(unit.framework) { sections.append(framework) }
        if let move = unit.move ?? host.moves?.first(where: { unit.unit_id != nil && $0.unit_id == unit.unit_id }) {
            sections.insert(movement(move), at: 0)
        } else if unit.activity == "moving" || unit.moved_from != nil || unit.move_notes != nil {
            var fields = [Field("From", unit.moved_from), Field("Destination", unit.activity == "moving" ? nil : hostID),
                          Field("Moved", timestamp(unit.moved_at))]
            fields += (unit.move_notes ?? []).prefix(8).compactMap { clean($0).map { Field("Note", $0) } }
            sections.insert(.init("Move", fields), at: 0)
        }
        if unit.isCommand || unit.role == "lane" || unit.process_kind == "runner" || unit.result != nil {
            sections.insert(result(unit), at: 0)
        }
        return sections
    }

    private func clean(_ input: String?) -> String? {
        guard let text = input, !text.isEmpty, store.client?.redacted(text) == text,
              text.range(of: #"(?i)[/\\=`$|;<>\p{Cc}]|--|secret|password|bearer|api[_-]key|argv|(?:^|[^a-z0-9])(?:token(?:$|[^a-z0-9])|sk-|ghp_)"#,
                         options: .regularExpression) == nil else { return nil }
        return String(decoding: text.utf8.prefix(1024), as: UTF8.self)
    }

    private func result(_ unit: UnitStatus) -> InspectionSection {
        let read = store.capabilities.contains(.inspect) ? lane : nil
        let result = read?.result ?? unit.result
        var fields = [Field("Status", clean(result?.status) ?? unit.activityLabel), Field("Summary", clean(result?.summary))]
        let end = seconds(read?.finished ?? unit.finished), start = seconds(unit.started)
        if unit.isCommand {
            fields.append(Field("Exit", (read?.exit ?? unit.exit).map(String.init)))
            fields.append(Field("Elapsed", end >= start && start > 0 ? "\((end - start).formatted()) s" : nil))
        }
        for sha in (result?.commits ?? []).prefix(16) where (7...64).contains(sha.utf8.count) && sha.allSatisfy({ $0.isASCII && $0.isHexDigit }) {
            fields.append(Field("Commit", sha, copy: true))
        }
        for (label, values) in [("Blocked", result?.blocked), ("Assumed", result?.assumed), ("Denied", result?.denied)] {
            for text in (values ?? []).prefix(16) {
                let note = label == "Denied" && !store.capabilities.contains(.inspect) ? nil : clean(text)
                fields.append(Field(label, note ?? "Review on Mac"))
            }
        }
        var seen = Set<String>()
        for raw in (result?.links ?? []).prefix(16) {
            guard raw.utf8.count <= 512, store.client?.redacted(raw) == raw,
                  raw.split(separator: "/").allSatisfy({ $0 != "." && $0 != ".." && clean(String($0)) != nil }),
                  raw.range(of: #"^https://[A-Za-z0-9.-]+(/[A-Za-z0-9._~/-]*)?\z"#, options: .regularExpression) != nil,
                  let url = URL(string: raw, encodingInvalidCharacters: false),
                  let name = url.host, name.contains("."), name.utf8.count <= 253,
                  name.components(separatedBy: ".").allSatisfy({ !$0.isEmpty && $0.utf8.count <= 63 &&
                      !$0.hasPrefix("-") && !$0.hasSuffix("-") }), seen.insert(raw).inserted else { continue }
            fields.append(Field("Recorded link", raw, url: url))
        }
        return .init(unit.isCommand ? "Command lane" : "Lane result", fields)
    }
}
