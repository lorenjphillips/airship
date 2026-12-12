import Foundation
import Observation

public enum PhoneAppearance: String, CaseIterable, Sendable {
    case system, light, dark
}

@MainActor @Observable
public final class PhonePreferences {
    public var appearance: PhoneAppearance {
        didSet { save(appearance.rawValue) }
    }
    private let save: (String) -> Void

    init(stored: String?, save: @escaping (String) -> Void) {
        appearance = stored.flatMap(PhoneAppearance.init(rawValue:)) ?? .system
        self.save = save
    }

    public convenience init(defaults: UserDefaults? = nil) {
        let key = "phone.appearance"
        self.init(stored: defaults?.string(forKey: key)) { defaults?.set($0, forKey: key) }
    }
}

public struct BridgeFeature: Identifiable, Sendable {
    public let id: MobileCapability
    public let state: Availability

    public var title: String {
        switch id {
        case .auto: "Automatic nudges"
        case .conversationSend: "Conversation identity checks"
        case .dialogRead: "Review dialogs"
        case .dialogReply: "Answer dialogs"
        case .foldersRead: "Browse folders"
        case .frameworkRead: "Framework roles and tiers"
        case .historyRead: "Browse history"
        case .historyResume: "Resume from history"
        case .inspect: "Inspect lane results"
        case .interrupt: "Interrupt a turn"
        case .lane: "Launch a lane"
        case .launchRead: "Thread launch options"
        case .liveSettings: "Edit session settings"
        case .providers: "Model providers"
        case .queueWrite: "Edit the server queue"
        case .refresh: "Refresh context"
        case .search: "Search conversations"
        case .sessionClose: "Close to history"
        case .sessionRestart: "Restart a session"
        case .sessionStop: "Stop a session"
        case .sessionTitle: "Edit titles"
        case .start: "Start a thread"
        case .transcript: "Chat transcripts"
        case .unitCommands: "Composer commands"
        case .usage: "Account usage"
        }
    }

    public var label: String {
        switch state {
        case .available: "Enabled"
        case .stale: "Last seen enabled"
        case .loading: "Checking"
        case .unsupported, .idle: "Not advertised"
        }
    }
}

public enum ConnectionGuidance: Equatable, Sendable {
    case setup, saved, refused, credentials, offline, demoOffline, empty, partial

    public var message: String {
        switch self {
        case .setup:
            "Use the private HTTPS address of your Airship controller and its mobile token. Try demo to explore with sample sessions."
        case .saved:
            "Reconnect to your saved controller or forget it to remove its address and token from this device."
        case .refused:
            "Check the address and request a current mobile token from the controller operator. If connected, disconnect before entering new details."
        case .credentials:
            "Unlock this device and try again. If removal failed, the saved connection is still in Keychain."
        case .offline:
            "Check your private network and that the controller’s bridge is running. Reconnect or refresh when reachable. Airship won’t resend messages."
        case .demoOffline:
            "You’re viewing the last sample snapshot. Turn off Offline demo to reconnect."
        case .empty:
            "The controller returned no hosts. Check its host inventory on the Mac, then refresh."
        case .partial:
            "Some hosts or decisions are unavailable. Check the controller and refresh before acting on cached data."
        }
    }
}

extension MobileStore {
    public var guidance: ConnectionGuidance? {
        if phase == .connecting || phase == .paused { return nil }
        if isDemo && demoOffline { return .demoOffline }
        let problem = connectionError ?? statusError ?? inboxError
        if problem?.kind == .unauthorized { return .refused }
        if problem?.kind == .credentials { return .credentials }
        if phase == .offline || problem?.kind == .offline { return .offline }
        if !isEstablished { return hasSavedConnection ? .saved : .setup }
        if hosts.isEmpty { return .empty }
        if inboxError != nil || !inboxHostErrors.isEmpty || hosts.contains(where: { !$0.acceptsWrites }) {
            return .partial
        }
        return nil
    }

    public var bridgeFeatures: [BridgeFeature] {
        MobileCapability.allCases.sorted { $0.rawValue < $1.rawValue }.map {
            BridgeFeature(id: $0, state: availability(of: $0))
        }
    }

    public var bridgeSummary: String {
        switch phase {
        case .connecting: "Checking bridge access…"
        case .paused, .offline: "Last known access. Refresh after reconnecting."
        case .disconnected: "Connect to check bridge access."
        case .online where capabilities.isEmpty:
            "Basic access only. Older or restricted bridges may advertise no optional features."
        case .online:
            "\(capabilities.count) of \(MobileCapability.allCases.count) optional features enabled. Host and session restrictions still apply."
        }
    }

    public var connectionDiagnostics: String {
        let mode = isDemo ? "Demo" : "Controller"
        let features = capabilities.map(\.rawValue).sorted().joined(separator: ", ")
        let issues = [connectionError, statusError, inboxError].compactMap { $0.map { String(describing: $0.kind) } }
        let report = [
            "Airship \(Self.phoneVersion) · airship/v1",
            "\(mode) · \(phase.label)",
            "Snapshot hosts \(hosts.count) · unavailable \(hosts.filter { !$0.acceptsWrites }.count)",
            "Inbox host errors \(inboxHostErrors.count) · notices \(notices.count)",
            "Read errors · \(issues.isEmpty ? "none" : issues.joined(separator: ", "))",
            "Advertised · \(features.isEmpty ? "none" : features)"
        ].joined(separator: "\n")
        return redactDiagnostic(report)
    }

    public static var phoneVersion: String {
        let info = Bundle.main.infoDictionary
        let version = info?["CFBundleShortVersionString"] as? String ?? "Unknown"
        let build = info?["CFBundleVersion"] as? String ?? "Unknown"
        return "\(version) (\(build))"
    }
}
