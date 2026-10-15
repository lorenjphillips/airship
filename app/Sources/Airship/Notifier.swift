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

/// `UNAuthorizationStatus` as Settings shows it: a short label and a tone, never the raw enum.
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
    /// What Settings offers next to the state.
    var action: String? { switch self { case .notAsked: return "Enable"; case .denied: return "Open System Settings"; default: return nil } }
}

@MainActor @Observable final class Notifier: NSObject, UNUserNotificationCenterDelegate {
    /// The state as a label ("Not asked", "Allowed", "Denied", "Provisional"); `state` carries the tone.
    var authorization: String { state.rawValue }
    var state = NotificationState.notAsked
    private var ledger = NotificationLedger()
    private let url: URL?
    private let enabled: Bool
    private var focus: [String: () -> Void] = [:]
    private let persistence = DispatchQueue(label: "airship.notification-state")
    init(url: URL?, enabled: Bool) {
        self.url = url; self.enabled = enabled
        if let url, let data = try? Data(contentsOf: url) { ledger = (try? JSONDecoder().decode(NotificationLedger.self, from: data)) ?? NotificationLedger() }
        super.init()
        if enabled, Bundle.main.bundleIdentifier != nil { UNUserNotificationCenter.current().delegate = self; checkAuthorization() }
    }
    func checkAuthorization() {
        guard enabled, Bundle.main.bundleIdentifier != nil else { return }
        UNUserNotificationCenter.current().getNotificationSettings { [weak self] settings in
            Task { @MainActor in self?.state = NotificationState(settings.authorizationStatus) }
        }
    }
    func requestAuthorization() {
        guard enabled, Bundle.main.bundleIdentifier != nil else { return }
        if state == .denied { openSystemSettings(); return }
        UNUserNotificationCenter.current().requestAuthorization(options: [.alert, .sound, .badge]) { [weak self] _, _ in Task { @MainActor in self?.checkAuthorization() } }
    }
    /// System Settings → Notifications for this app (the only way back from "Denied").
    func openSystemSettings() {
        if let url = URL(string: "x-apple.systempreferences:com.apple.Notifications-Settings.extension?id=" + AppIdentity.bundleID) { NSWorkspace.shared.open(url) }
    }
    func consume(host: String, frame: HostStatus, focus handler: @escaping (String?) -> Void, decisionFocus: @escaping (String) -> Void = { _ in }) {
        for event in (frame.events ?? []).sorted(by: { ($0.seq ?? 0) < ($1.seq ?? 0) }) {
            guard let seq = event.seq else { continue }
            let id = "\(host):\(seq)"
            if event.type == "decision", let key = event.key, key.hasPrefix("decision:") {
                focus[id] = { decisionFocus(String(key.dropFirst("decision:".count))) }
            } else { focus[id] = { handler(event.unit) } }
            guard ledger.take(host: host, seq: seq) else { continue }
            post(id: id, title: event.unit.map { "\($0) · \(host)" } ?? event.title ?? host, body: event.body ?? event.title ?? event.type ?? "Needs you", urgent: event.level == "urgent", quiet: event.level == "quiet")
        }
        if let pct = frame.metrics?.mem_free_pct, pct < 15 { appEvent(key: "memory:\(host)", title: "Memory low · \(host)", body: "\(String(format: "%.0f", pct))% free") }
        else { ledger.keys.remove("memory:\(host)") }
        for unit in frame.units ?? [] where unit.role == "lane" && ["done", "failed"].contains(unit.activity ?? "") {
            let key = NotificationLedger.laneKey(host: host, unit: unit.displayName, started: unit.started)
            if ledger.take(key: key) {
                focus[key] = { handler(unit.displayName) }
                post(id: key, title: "\(unit.displayName) · \(host)", body: unit.last_message ?? (unit.activity == "failed" ? "Lane failed" : "Lane finished"), urgent: false, quiet: true)
            }
        }
        save()
    }
    func unreachable(_ host: String, duration: Double) {
        if duration > 30 { appEvent(key: "unreachable:\(host)", title: "Not reporting · \(host)", body: "No status for \(Int(duration)) s") }
        else if duration == 0 { ledger.keys.remove("unreachable:\(host)"); save() }
    }
    func appEvent(key: String, title: String, body: String) {
        guard ledger.take(key: key) else { return }
        save(); post(id: key, title: title, body: body, urgent: false, quiet: false)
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
    private func post(id: String, title: String, body: String, urgent: Bool, quiet: Bool) {
        guard enabled else { return }
        guard Bundle.main.bundleIdentifier != nil else { if !quiet { fallback(title, body) }; return }
        let center = UNUserNotificationCenter.current()
        center.getNotificationSettings { [weak self] settings in
            Task { @MainActor in
                guard let self else { return }
                self.state = NotificationState(settings.authorizationStatus)
                if settings.authorizationStatus == .authorized || settings.authorizationStatus == .provisional {
                    let content = UNMutableNotificationContent(); content.title = title; content.body = body
                    if !quiet { content.sound = .default }
                    content.interruptionLevel = quiet ? .passive : urgent ? .timeSensitive : .active
                    do { try await center.add(UNNotificationRequest(identifier: id, content: content, trigger: nil)) }
                    catch { if !quiet { self.fallback(title, body) } }
                } else if !quiet { self.fallback(title, body) }
            }
        }
    }
    private func fallback(_ title: String, _ body: String) {
        func quote(_ s: String) -> String { "\"" + s.replacingOccurrences(of: "\\", with: "\\\\").replacingOccurrences(of: "\"", with: "\\\"").replacingOccurrences(of: "\n", with: "\\n") + "\"" }
        Task { _ = await Shell.run("/usr/bin/osascript", ["-e", "display notification \(quote(body)) with title \(quote(title))"], timeout: 5) }
    }
    nonisolated func userNotificationCenter(_ center: UNUserNotificationCenter, didReceive response: UNNotificationResponse, withCompletionHandler completionHandler: @escaping () -> Void) {
        Task { @MainActor in focus[response.notification.request.identifier]?(); completionHandler() }
    }
    nonisolated func userNotificationCenter(_ center: UNUserNotificationCenter, willPresent notification: UNNotification, withCompletionHandler completionHandler: @escaping (UNNotificationPresentationOptions) -> Void) { completionHandler(notification.request.content.interruptionLevel == .passive ? [.list] : [.banner, .sound]) }
}
