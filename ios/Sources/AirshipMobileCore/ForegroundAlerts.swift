import Foundation

public struct ForegroundAlert: Identifiable, Equatable, Sendable {
    public let id = UUID()
    public let host: String
    public let title: String
    let route: MobileRoute
}

public struct ForegroundAlerts {
    public private(set) var items: [ForegroundAlert] = []
    public var count: Int { items.count }
    public let enabled: Bool
    private var states: [String: HostAlerts] = [:]
    private var last: TimeInterval?

    init(enabled: Bool = false) { self.enabled = enabled }

    mutating func pause() {
        states.removeAll()
        last = nil
    }

    mutating func clear() { items.removeAll() }

    mutating func remove(_ id: UUID) { items.removeAll { $0.id == id } }

    @MainActor
    mutating func project(_ store: MobileStore, now: TimeInterval) {
        guard enabled, store.isForeground, store.isEstablished else { return }
        guard store.phase == .online else {
            pause()
            return
        }
        if let last, !(0...60).contains(now - last) { pause() }
        last = now
        var next: [String: HostAlerts] = [:]
        let asks = Dictionary(grouping: store.decisions.filter(\.isOpen).compactMap(\.reference), by: \.host)
        for section in store.directory.sections {
            guard next.count < 64, case .host(let host) = section.id, validHost(host) else { continue }
            var state = states[host] ?? HostAlerts()
            func add(_ title: String, _ route: MobileRoute) {
                items.insert(ForegroundAlert(host: host, title: title, route: route), at: 0)
                if items.count > 32 { items.removeLast() }
            }
            if section.host.acceptsWrites {
                state.update(section, host: host, directory: store.directory,
                             asks: store.inboxIssue(on: host) == nil ? asks[host] ?? [] : nil, add: add)
            } else if state.live {
                if let start = state.outage {
                    if now - start >= 30, !state.reported {
                        state.reported = true
                        add("Host not reporting", .host(host))
                    }
                } else { state.outage = now }
            }
            next[host] = state
        }
        states = next
    }
}

private struct RecentTransitions<Key: Hashable> {
    private var recent: [Key] = []

    mutating func changes(_ keys: [Key]) -> [Key] {
        let known = Set(recent)
        var seen = Set<Key>()
        let current = keys.filter { seen.insert($0).inserted }
        recent = Array((current + recent.filter { !seen.contains($0) }).prefix(512))
        return current.filter { !known.contains($0) }
    }
}

private struct HostAlerts {
    var live = false
    var outage: TimeInterval?
    var reported = false
    private var low = false
    private var sequence = 0
    private var inboxReady = false
    private var decisions = RecentTransitions<DecisionReference>()
    private var finished = RecentTransitions<SessionLink>()

    mutating func update(_ section: SessionSection, host: String, directory: SessionDirectory,
                         asks: [DecisionReference]?, add: (String, MobileRoute) -> Void) {
        outage = nil
        reported = false
        let frame = section.host
        if let free = frame.metrics?.mem_free_pct, (0...100).contains(free) {
            if live, free < 15, !low { add("Memory low", .host(host)) }
            low = free < 15
        }
        var current = Array((asks ?? []).prefix(256))
        let events = (frame.events ?? []).filter { ($0.seq ?? 0) > sequence && ($0.host == nil || $0.host == host) }
            .sorted { ($0.seq ?? 0) < ($1.seq ?? 0) }
        for event in events {
            guard let seq = event.seq, seq > sequence else { continue }
            sequence = seq
            if event.type == "decision", let key = event.key, key.hasPrefix("decision:"),
               let ref = try? DecisionReference(host: host, decisionID: String(key.dropFirst("decision:".count))) {
                current.append(ref)
                continue
            }
            guard live else { continue }
            if let name = event.unit, let target = directory.session(named: name, on: host),
               let unit = directory.unit(target), let link = SessionLink(target, unit) {
                if event.type == "blocked" {
                    add("Session needs attention", .blocker(link))
                } else { add("Session update", .session(link)) }
            } else { add("Host update", .host(host)) }
        }
        for ref in decisions.changes(current) where live && inboxReady {
            add("New decision", .decision(ref))
        }
        if asks != nil { inboxReady = true }
        var completed: [SessionLink] = []
        for row in section.sessions + section.lanes where row.unit.role == "lane" {
            guard ["done", "failed"].contains(row.unit.activity ?? ""),
                  let link = SessionLink(row.id, row.unit) else { continue }
            completed.append(link)
            if completed.count == 256 { break }
        }
        for link in finished.changes(completed) where live {
            add(directory.unit(link.target)?.activity == "done" ? "Lane finished" : "Lane failed", .session(link))
        }
        live = true
    }
}

extension MobileStore {
    public var alertsEnabled: Bool {
        get { alerts.enabled }
        set {
            guard alerts.enabled != newValue else { return }
            alerts = ForegroundAlerts(enabled: newValue)
            projectAlerts()
        }
    }

    func projectAlerts() {
        guard alerts.enabled else { return }
        var next = alerts
        next.project(self, now: alertClock())
        alerts = next
    }

    public func clearAlerts() { alerts.clear() }
}
