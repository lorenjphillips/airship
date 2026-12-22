import Foundation
@preconcurrency import UserNotifications
import Observation
import AppKit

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
    var delivers: Bool { self == .allowed || self == .provisional }
}

struct NotificationPost: Equatable {
    var id: String
    var kind: NotificationClass
    var subject: String
    var machine: String
    var body: String
    var thread: String
    var target: NotificationTarget
    var host: String
    var unit: String?
    var sound = false
    var title: String { machine.isEmpty ? subject : subject.isEmpty ? machine : subject + " · " + machine }
}

@MainActor @Observable final class Notifier: NSObject, UNUserNotificationCenterDelegate {
    static let silence: TimeInterval = 300
    static let gap: TimeInterval = 60
    static let settling: TimeInterval = 60
    static let burst: TimeInterval = 30
    private struct Early { var post: NotificationPost; var notice: OpenNotice; var since: Date }

    let preferences: NotificationPreferences
    private(set) var state = NotificationState.notAsked
    @ObservationIgnored private var ledger: NotificationLedger
    @ObservationIgnored private var saved: NotificationLedger
    @ObservationIgnored private let url: URL?
    @ObservationIgnored private let enabled: Bool
    @ObservationIgnored private let persistence = DispatchQueue(label: "airship.notification-state")
    @ObservationIgnored private var asked = false
    @ObservationIgnored private var names = NotificationNames()
    @ObservationIgnored private var live: Set<String> = []
    @ObservationIgnored private var returning: Set<String> = []
    @ObservationIgnored private var epoch: Date
    @ObservationIgnored private var checked: Date
    @ObservationIgnored private var waiting: [String: Date] = [:]
    @ObservationIgnored private var early: [Early] = []
    @ObservationIgnored private var pending: [NotificationClass: (since: Date, posts: [NotificationPost])] = [:]
    @ObservationIgnored private var low: [String: (since: Date, label: String, free: Double)] = [:]
    @ObservationIgnored private var offered: Date?
    @ObservationIgnored private var sending: Set<String> = []
    @ObservationIgnored var onPost: ((NotificationPost) -> Void)?
    @ObservationIgnored var onWithdraw: ((String) -> Void)?
    @ObservationIgnored var open: (NotificationTarget) -> Void = { _ in }
    @ObservationIgnored var isViewing: (_ host: String, _ unit: String) -> Bool = { _, _ in false }

    init(url: URL?, enabled: Bool, preferences: UserDefaults? = nil, now: Date = Date()) {
        self.url = url; self.enabled = enabled
        self.preferences = NotificationPreferences(preferences)
        let loaded = NotificationLedger.load(url)
        ledger = loaded; saved = loaded; epoch = now; checked = now
        super.init()
        if available { UNUserNotificationCenter.current().delegate = self; checkAuthorization() }
    }
    private var available: Bool { enabled && Bundle.main.bundleIdentifier != nil }

    func checkAuthorization() {
        guard available else { return }
        UNUserNotificationCenter.current().getNotificationSettings { [weak self] settings in
            Task { @MainActor in
                guard let self else { return }
                self.state = NotificationState(settings.authorizationStatus)
                if settings.authorizationStatus == .notDetermined, !self.asked { self.asked = true; self.requestAuthorization() }
            }
        }
    }
    func requestAuthorization() {
        guard available else { return }
        if state == .denied { openSystemSettings(); return }
        UNUserNotificationCenter.current().requestAuthorization(options: [.alert, .sound, .badge]) { [weak self] _, _ in Task { @MainActor in self?.checkAuthorization() } }
    }
    func openSystemSettings() {
        if let url = URL(string: "x-apple.systempreferences:com.apple.Notifications-Settings.extension?id=" + AppIdentity.bundleID) { NSWorkspace.shared.open(url) }
    }

    func consume(host: String, label: String? = nil, frame: HostStatus, now: Date = Date()) {
        guard frame.reachable != false, frame.error == nil else { return }
        noticeGap(now)
        let name = label ?? host
        let catching = live.insert(host).inserted || returning.contains(host)
        returning.remove(host)
        if catching { waiting = [:] }
        names.update(host, frame)
        reconcile(host, frame, now)
        for event in (frame.events ?? []).sorted(by: { ($0.seq ?? 0) < ($1.seq ?? 0) }) {
            guard let seq = event.seq, ledger.take(host: host, seq: seq) else { continue }
            let settled = now.timeIntervalSince(epoch) < Self.settling && (event.ts.map { $0 < epoch.timeIntervalSince1970.rounded(.down) } ?? false)
            accept(event, seq: seq, host: host, label: name, frame: frame, old: catching || settled, now: now)
        }
        if let free = frame.metrics?.memoryFreePercent {
            if free < 15 { low[host] = (low[host]?.since ?? now, name, free) } else { low[host] = nil; recover("memory:" + host) }
        } else { low[host] = nil }
        save()
    }
    private func accept(_ event: HostEvent, seq: Int, host: String, label: String, frame: HostStatus, old: Bool, now: Date) {
        let kind = NotificationClass(event), notice = OpenNotice(host: host, event: event)
        let unit = event.unit
        let target: NotificationTarget = notice.decision.map { .decision($0) } ?? unit.map { .thread(host: host, unit: $0) } ?? (kind == .needsYou ? .inbox : .machine(host))
        let post = NotificationPost(id: "\(host):\(seq)", kind: kind, subject: unit.map { names.subject(host, $0) } ?? (kind == .needsYou ? "Question" : ""),
                                    machine: label, body: Self.phrase(event, kind: kind, frame: frame), thread: unit.map { names.thread(host, $0) } ?? "machine:" + host,
                                    target: target, host: host, unit: unit)
        guard kind == .needsYou else {
            if !old { enqueue(post, now: now) }
            return
        }
        let standing = notice.standing(in: frame)
        switch standing {
        case .holds: raise(post, notice, now: now)
        case .unknown where !old: raise(post, notice, now: now)
        case .gone where !old: deliver(post, now: now)
        case .over where !old, .unknown: early.append(Early(post: post, notice: notice, since: now))
        default: break
        }
    }
    private static func phrase(_ event: HostEvent, kind: NotificationClass, frame: HostStatus) -> String {
        let text = event.body.flatMap { $0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? nil : $0 }
        switch event.type {
        case "decision", "blocked": return text ?? "Waiting for your answer"
        case "restart_giveup": return "Stopped after too many restarts"
        case "restarted": return "Restarted"
        case "stop_failure": return "A turn ended with an error"
        case "exited":
            if kind == .needsYou { return "Ended unexpectedly" }
            let failed = frame.units?.contains { $0.displayName == event.unit && $0.activity == "failed" } == true || frame.history?.contains { $0.name == event.unit && $0.failed } == true
            return failed ? "Ended with a failure" : "Ended"
        case "move": return "Move " + (event.data?["state"]?.string?.replacingOccurrences(of: "_", with: " ") ?? "changed")
        default: return NotificationNames.readable(text) ?? NotificationNames.readable(event.title) ?? "Needs a look"
        }
    }
    private func raise(_ post: NotificationPost, _ notice: OpenNotice, now: Date) {
        if deliver(post, now: now), notice.isTracked { ledger.notices = (ledger.notices ?? [:]).merging([post.id: notice]) { $1 } }
    }
    private func reconcile(_ host: String, _ frame: HostStatus, _ now: Date) {
        for (id, notice) in ledger.notices ?? [:] where notice.host == host && [.over, .gone].contains(notice.standing(in: frame)) {
            ledger.notices?[id] = nil
            withdraw(id)
        }
        let held = early
        early = held.filter { $0.post.host != host }
        for item in held where item.post.host == host {
            if item.notice.standing(in: frame) == .holds { raise(item.post, item.notice, now: now) }
            else if now.timeIntervalSince(item.since) < Self.settling { early.append(item) }
        }
    }
    var endedCount: Int { (ledger.notices ?? [:]).values.filter(\.isEnding).count }
    static func isQuietPrompt(_ unit: Unit, events: [HostEvent]?) -> Bool {
        let prompts = (events ?? []).filter { event in
            guard event.type == "blocked", event.unit == unit.displayName else { return false }
            guard let raised = event.data?["fingerprint"]?.string, let current = unit.blocked?.fingerprint else { return true }
            return raised == current
        }
        return prompts.max { ($0.seq ?? 0) < ($1.seq ?? 0) }.map { NotificationClass($0) == .activity } ?? false
    }

    func orchestrators(_ rows: [(host: String, label: String, unit: Unit, running: Int)], now: Date = Date()) {
        var next: [String: Date] = [:]
        for row in rows {
            let key = row.host + ":" + row.unit.commandTarget
            if row.running > 0 { next[key] = now; continue }
            guard let since = waiting[key] else { continue }
            switch row.unit.activity {
            case "stopped", "done", "failed": continue
            case "idle", "asked":
                guard now.timeIntervalSince(since) >= Self.settling else { next[key] = since; continue }
                let name = row.unit.displayName
                enqueue(NotificationPost(id: "finished:\(key):\(Int(now.timeIntervalSince1970))", kind: .finished, subject: names.subject(row.host, name), machine: row.label,
                                         body: "Finished, and so have its lanes", thread: names.thread(row.host, name), target: .thread(host: row.host, unit: name), host: row.host, unit: name), now: now)
            default: next[key] = now
            }
        }
        waiting = next
    }

    func settle(now: Date = Date()) {
        epoch = now; checked = now
        returning = live; waiting = [:]
        for post in pending[.machine]?.posts ?? [] { ledger.keys.remove(post.id) }
        pending = [:]
        for host in low.keys { low[host]?.since = now }
    }
    private func noticeGap(_ now: Date) {
        if now.timeIntervalSince(checked) > Self.gap { settle(now: now) }
        checked = now
    }
    func unreachable(_ host: String, label: String? = nil, stale: Bool, seen: Date?, now: Date = Date()) {
        noticeGap(now)
        guard stale else { recover("unreachable:" + host); save(); return }
        low[host] = nil
        guard live.contains(host), let seen else { return }
        let duration = now.timeIntervalSince(max(seen, epoch))
        if duration > Self.gap { returning.insert(host) }
        if duration > Self.silence { report("unreachable:" + host, host: host, label: label ?? host, body: "Not reporting for \(Int(duration / 60)) minutes", now: now) }
    }
    func advance(now: Date = Date()) {
        noticeGap(now)
        if let until = preferences.pausedUntil, now >= until { preferences.pause(until: nil) }
        for (host, row) in low where now.timeIntervalSince(row.since) >= Self.silence {
            report("memory:" + host, host: host, label: row.label, body: "Memory is low: \(Int(row.free))% free", now: now)
        }
        for (kind, batch) in pending where now.timeIntervalSince(batch.since) >= Self.burst {
            pending[kind] = nil
            flush(kind, batch.posts, now: now)
        }
        save()
    }
    private func report(_ key: String, host: String, label: String, body: String, now: Date) {
        guard ledger.take(key: key) else { return }
        enqueue(NotificationPost(id: key, kind: .machine, subject: "", machine: label, body: body, thread: "machine:" + host, target: .machine(host), host: host), now: now)
    }
    private func recover(_ key: String) {
        guard ledger.keys.remove(key) != nil else { return }
        pending[.machine]?.posts.removeAll { $0.id == key }
        withdraw(key)
        for (id, members) in ledger.groups ?? [:] where members.contains(key) {
            let rest = members.subtracting([key])
            ledger.groups?[id] = rest.isEmpty ? nil : rest
            if rest.isEmpty { withdraw(id) }
        }
    }
    private func enqueue(_ post: NotificationPost, now: Date) {
        guard preferences.effective(post.kind, now: now) != .off else { return }
        pending[post.kind, default: (now, [])].posts.append(post)
    }
    private func flush(_ kind: NotificationClass, _ posts: [NotificationPost], now: Date) {
        let posts = posts.filter { post in !(post.unit.map { isViewing(post.host, $0) } ?? false) }
        guard var post = posts.last else { return }
        guard posts.count > 1 else { deliver(post, now: now); return }
        let threads = Set(posts.map(\.thread)), sources = Set(posts.map { $0.host + "|" + ($0.unit ?? "") })
        post.id = kind.rawValue + ":burst:" + posts[0].id
        if sources.count > 1 {
            var titles: [String] = []
            for title in posts.map(\.title) where !titles.contains(title) { titles.append(title) }
            post.subject = kind == .finished ? "\(sources.count) threads finished" : kind == .machine ? "\(sources.count) machines need a look" : "\(posts.count) lane updates"
            post.machine = ""
            post.body = titles.prefix(3).joined(separator: ", ") + (titles.count > 3 ? " and \(titles.count - 3) more" : "")
            if threads.count > 1 { post.thread = kind.rawValue }
        } else if kind == .machine { post.body = posts.map(\.body).joined(separator: ". ") }
        if kind == .machine, posts.allSatisfy({ ledger.keys.contains($0.id) }) { ledger.groups = (ledger.groups ?? [:]).merging([post.id: Set(posts.map(\.id))]) { $1 } }
        deliver(post, now: now)
    }

    func offerEvacuation(label: String, now: Date = Date()) {
        if let offered, now.timeIntervalSince(offered) < 1800 { return }
        offered = now
        deliver(NotificationPost(id: "evacuate", kind: .needsYou, subject: "Evacuate this Mac?", machine: label, body: "Moves take a few minutes and need it awake.",
                                 thread: "evacuate", target: .inbox, host: ""), now: now)
    }
    func sendTest(label: String) {
        send(NotificationPost(id: "test", kind: .needsYou, subject: "Test notification", machine: label, body: "Notifications from Airship reach this Mac.",
                              thread: "test", target: .inbox, host: "", sound: preferences.style(.needsYou) == .sound))
    }
    @discardableResult private func deliver(_ post: NotificationPost, now: Date) -> Bool {
        let style = preferences.effective(post.kind, now: now)
        if style == .off { return false }
        if let unit = post.unit, isViewing(post.host, unit) { return false }
        var post = post
        post.sound = style == .sound
        send(post)
        return true
    }
    private func send(_ post: NotificationPost) {
        onPost?(post)
        guard available else { return }
        sending.insert(post.id)
        let center = UNUserNotificationCenter.current()
        center.getNotificationSettings { [weak self] settings in
            Task { @MainActor in
                guard let self else { return }
                self.state = NotificationState(settings.authorizationStatus)
                guard self.state.delivers, self.sending.contains(post.id) else { self.sending.remove(post.id); return }
                let content = UNMutableNotificationContent()
                content.title = post.title; content.body = post.body; content.threadIdentifier = post.thread
                if post.sound { content.sound = .default }
                content.interruptionLevel = post.kind == .needsYou ? .timeSensitive : .active
                if let target = try? JSONEncoder().encode(post.target) { content.userInfo = ["target": target] }
                do { try await center.add(UNNotificationRequest(identifier: post.id, content: content, trigger: nil)) }
                catch { NSLog("Airship: notification failed: %@", error.localizedDescription) }
                if self.sending.remove(post.id) == nil { center.removeDeliveredNotifications(withIdentifiers: [post.id]) }
            }
        }
    }
    func withdraw(_ id: String) {
        onWithdraw?(id)
        guard available else { return }
        sending.remove(id)
        UNUserNotificationCenter.current().removeDeliveredNotifications(withIdentifiers: [id])
    }

    private func save() {
        guard ledger != saved else { return }
        saved = ledger
        guard let url, let data = try? JSONEncoder().encode(ledger) else { return }
        persistence.async {
            do { try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true); try data.write(to: url, options: .atomic) }
            catch { NSLog("Airship: notification state save failed: %@", error.localizedDescription) }
        }
    }
    func flush() { persistence.sync {} }
    nonisolated func userNotificationCenter(_ center: UNUserNotificationCenter, didReceive response: UNNotificationResponse, withCompletionHandler completionHandler: @escaping () -> Void) {
        let target = (response.notification.request.content.userInfo["target"] as? Data).flatMap { try? JSONDecoder().decode(NotificationTarget.self, from: $0) }
        Task { @MainActor in open(target ?? .inbox); completionHandler() }
    }
    nonisolated func userNotificationCenter(_ center: UNUserNotificationCenter, willPresent notification: UNNotification, withCompletionHandler completionHandler: @escaping (UNNotificationPresentationOptions) -> Void) { completionHandler([.banner, .list, .sound]) }
}
