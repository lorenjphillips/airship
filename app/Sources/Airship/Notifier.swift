import Foundation
@preconcurrency import UserNotifications
import Observation
import AppKit

struct NotificationLedger: Codable {
    var sequences: [String: Int] = [:]
    var keys: Set<String> = []
    mutating func take(host: String, seq: Int) -> Bool {
        guard seq > (sequences[host] ?? 0) else { return false }
        sequences[host] = seq; return true
    }
    mutating func take(key: String) -> Bool { keys.insert(key).inserted }
    static func laneKey(host: String, unit: String, started: Double?) -> String { "lane:\(host):\(unit):\(started ?? 0)" }
}

enum NotificationState: String {
    case notAsked = "Not asked", allowed = "Allowed", denied = "Denied", provisional = "Provisional"
    init(_ status: UNAuthorizationStatus) {
        switch status {
        case .authorized, .ephemeral: self = .allowed
        case .denied: self = .denied
        case .provisional: self = .provisional
        default: self = .notAsked
        }
    }
    var tone: Tone { switch self { case .allowed: return .ok; case .denied: return .bad; case .provisional: return .warn; case .notAsked: return .neutral } }
    var action: String? { switch self { case .notAsked: return "Enable"; case .denied: return "Open System Settings"; default: return nil } }
}

@MainActor @Observable final class Notifier: NSObject, UNUserNotificationCenterDelegate {
    var authorization: String { state.rawValue }
    var state = NotificationState.notAsked
    private var ledger = NotificationLedger()
    private let url: URL?
    private let enabled: Bool
    private var focus: [String: () -> Void] = [:]
    private let persistence = DispatchQueue(label: "airship.notification-state")
    private var asked = false
    private var live: Set<String> = []
    private var epoch = Date()
    private var checked = Date()
    static func conversationTitle(_ unit: Unit, host: String) -> String { unit.displayName + " · " + host }
    static let silence: TimeInterval = 30
    static let gap: TimeInterval = 60
    static let settling: TimeInterval = 60
    @ObservationIgnored private var waiting: [String: Date] = [:]
    @ObservationIgnored var onPost: ((_ title: String, _ alert: Alert) -> Void)?
    enum Alert { case sound, quiet, normal, urgent }
    init(url: URL?, enabled: Bool) {
        self.url = url; self.enabled = enabled
        if let url, let data = try? Data(contentsOf: url) { ledger = (try? JSONDecoder().decode(NotificationLedger.self, from: data)) ?? NotificationLedger() }
        super.init()
        if enabled, Bundle.main.bundleIdentifier != nil { UNUserNotificationCenter.current().delegate = self; checkAuthorization() }
    }
    func checkAuthorization() {
        guard enabled, Bundle.main.bundleIdentifier != nil else { return }
        UNUserNotificationCenter.current().getNotificationSettings { [weak self] settings in
            Task { @MainActor in
                guard let self else { return }
                self.state = NotificationState(settings.authorizationStatus)
                if settings.authorizationStatus == .notDetermined, !self.asked { self.asked = true; self.requestAuthorization() }
            }
        }
    }
    func requestAuthorization() {
        guard enabled, Bundle.main.bundleIdentifier != nil else { return }
        if state == .denied { openSystemSettings(); return }
        UNUserNotificationCenter.current().requestAuthorization(options: [.alert, .sound, .badge]) { [weak self] _, _ in Task { @MainActor in self?.checkAuthorization() } }
    }
    func openSystemSettings() {
        if let url = URL(string: "x-apple.systempreferences:com.apple.Notifications-Settings.extension?id=" + AppIdentity.bundleID) { NSWorkspace.shared.open(url) }
    }
    func consume(host: String, label: String? = nil, frame: HostStatus, focus handler: @escaping (String?) -> Void, decisionFocus: @escaping (String) -> Void = { _ in }) {
        let first = live.insert(host).inserted
        let lanes = Set((frame.units ?? []).filter { $0.roleName == "lane" }.map(\.displayName))
        var chime: String?
        let name = label ?? host
        for event in (frame.events ?? []).sorted(by: { ($0.seq ?? 0) < ($1.seq ?? 0) }) {
            guard let seq = event.seq else { continue }
            let id = "\(host):\(seq)"
            if event.type == "decision", let key = event.key, key.hasPrefix("decision:") {
                focus[id] = { decisionFocus(String(key.dropFirst("decision:".count))) }
            } else { focus[id] = { handler(event.unit) } }
            guard ledger.take(host: host, seq: seq) else { continue }
            if event.level == "quiet" { focus[id] = nil; continue }
            if event.type == "exited", let unit = event.unit, lanes.contains(unit) { chime = id; focus[id] = nil; continue }
            post(id: id, title: event.unit.map { "\($0) · \(name)" } ?? event.title ?? name, body: event.body ?? event.title ?? event.type ?? "Needs you", alert: event.level == "urgent" ? .urgent : event.level == "quiet" ? .quiet : .normal)
        }
        if let pct = frame.metrics?.memoryFreePercent, pct < 15 { appEvent(key: "memory:\(host)", title: "Memory low · \(name)", body: "\(String(format: "%.0f", pct))% free") }
        else { ledger.keys.remove("memory:\(host)") }
        for unit in frame.units ?? [] where unit.role == "lane" && ["done", "failed"].contains(unit.activity ?? "") {
            let key = NotificationLedger.laneKey(host: host, unit: unit.displayName, started: unit.started)
            if ledger.take(key: key) { chime = key }
        }
        if let chime, !first { post(id: chime, title: "", body: "", alert: .sound) }
        save()
    }
    func orchestrators(_ rows: [(host: String, label: String, unit: Unit, running: Int)], now: Date = Date(), focus handler: @escaping (String, String) -> Void) {
        var next: [String: Date] = [:]
        for row in rows {
            let key = row.host + ":" + row.unit.commandTarget
            if row.running > 0 { next[key] = now; continue }
            guard let since = waiting[key] else { continue }
            switch row.unit.activity {
            case "stopped", "done", "failed": continue
            case "idle", "asked":
                guard now.timeIntervalSince(since) >= Self.settling else { next[key] = since; continue }
                let id = "finished:\(key):\(Int(now.timeIntervalSince1970))"
                focus[id] = { handler(row.host, row.unit.displayName) }
                post(id: id, title: Self.conversationTitle(row.unit, host: row.label), body: "Finished, and so have its lanes", alert: .normal)
            default: next[key] = now
            }
        }
        waiting = next
    }
    func settle(now: Date = Date()) { epoch = now; checked = now }
    func unreachable(_ host: String, label: String? = nil, stale: Bool, seen: Date?, now: Date = Date()) {
        if now.timeIntervalSince(checked) > Self.gap { epoch = now }
        checked = now
        guard stale else {
            if ledger.keys.remove("unreachable:\(host)") != nil { save() }
            return
        }
        guard live.contains(host), let seen else { return }
        let duration = now.timeIntervalSince(max(seen, epoch))
        if duration > Self.silence { appEvent(key: "unreachable:\(host)", title: "Not reporting · \(label ?? host)", body: "No status for \(Int(duration)) s") }
    }
    func appEvent(key: String, title: String, body: String) {
        guard ledger.take(key: key) else { return }
        save(); post(id: key, title: title, body: body, alert: .normal)
    }
    private func save() {
        guard let url else { return }
        guard let data = try? JSONEncoder().encode(ledger) else { return }
        persistence.async {
            do { try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true); try data.write(to: url, options: .atomic) }
            catch { NSLog("Airship: notification state save failed: %@", error.localizedDescription) }
        }
    }
    func flush() { persistence.sync {} }
    private func post(id: String, title: String, body: String, alert: Alert) {
        onPost?(title, alert)
        guard enabled else { return }
        guard Bundle.main.bundleIdentifier != nil else { return }
        let center = UNUserNotificationCenter.current()
        center.getNotificationSettings { [weak self] settings in
            Task { @MainActor in
                guard let self else { return }
                self.state = NotificationState(settings.authorizationStatus)
                if settings.authorizationStatus == .authorized || settings.authorizationStatus == .provisional {
                    let content = UNMutableNotificationContent(); content.title = title; content.body = body
                    if alert != .quiet { content.sound = .default }
                    content.interruptionLevel = alert == .quiet ? .passive : alert == .urgent ? .timeSensitive : .active
                    do { try await center.add(UNNotificationRequest(identifier: id, content: content, trigger: nil)) }
                    catch { NSLog("Airship: notification failed: %@", error.localizedDescription) }
                }
            }
        }
    }
    nonisolated func userNotificationCenter(_ center: UNUserNotificationCenter, didReceive response: UNNotificationResponse, withCompletionHandler completionHandler: @escaping () -> Void) {
        Task { @MainActor in focus[response.notification.request.identifier]?(); completionHandler() }
    }
    nonisolated func userNotificationCenter(_ center: UNUserNotificationCenter, willPresent notification: UNNotification, withCompletionHandler completionHandler: @escaping (UNNotificationPresentationOptions) -> Void) { completionHandler(notification.request.content.interruptionLevel == .passive ? [.list] : [.banner, .sound]) }
}
