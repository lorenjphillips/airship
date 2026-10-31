import Foundation

struct ConversationInput: Codable, Identifiable {
    enum Phase: String, Codable {
        case submitting, accepted, queued, attempted, delivered, unknown, notAttempted, drafted
    }
    var id = UUID().uuidString
    var text: String
    var attachments: [DraftAttachment] = []
    var command: [String]
    var created = Date().timeIntervalSince1970
    var session: String?
    var messageID: String?
    var operationID: String?
    var hostCreated: Double?
    var phase = Phase.submitting
    var failure: Envelope?
    var transcriptEvent: String?
    var label: String {
        switch phase {
        case .submitting: "Requesting acceptance…"
        case .accepted: "Accepted by host · checking delivery"
        case .queued: "Accepted · queued for input"
        case .attempted: "Input attempted · checking delivery"
        case .delivered: "Delivered · waiting for reply"
        case .unknown: "Outcome unknown · inspect before retrying"
        case .notAttempted: "Not sent · draft preserved"
        case .drafted: "Placed in Terminal · press Return there"
        }
    }
    var fenced: Bool { [.submitting, .accepted, .attempted, .unknown].contains(phase) }
    mutating func complete(_ result: Envelope) {
        operationID = result.error?.details?["operation_id"]?.string ?? operationID
        messageID = result.data?["message_id"]?.string ?? result.error?.details?["message_id"]?.string ?? messageID
        if result.succeeded {
            switch result.data?["result"]?.string {
            case "queued": phase = .queued
            case "sent": phase = .delivered
            case "drafted": phase = .drafted
            default: phase = .unknown
            }
            failure = phase == .unknown ? .local("operation_outcome_unknown", "Message acceptance could not be verified", hint: "Inspect the operation and queue before retrying.") : nil
        } else {
            phase = operationID != nil || messageID != nil || ["operation_outcome_unknown", "terminal_delivery_unknown", "decision_delivery_unknown", "not_submitted"].contains(result.code ?? "") ? .unknown : .notAttempted
            failure = result
        }
    }
    mutating func observe(_ message: QueuedMessage) {
        guard matches(message) else { return }
        messageID = message.id; operationID = message.operation ?? operationID
        hostCreated = message.created ?? hostCreated
        session = message.session_id ?? session
        guard phase != .delivered else { return }
        switch message.status {
        case "pending": phase = .queued
        case "delivering": phase = .attempted
        case "delivered": phase = .delivered
        case "delivery_unknown": phase = .unknown
        default: return
        }
        if !fenced { failure = nil }
    }
    func matches(_ message: QueuedMessage) -> Bool {
        message.id == messageID || operationID != nil && message.operation == operationID
    }
}

/// Local UI state, scoped by host and unit. Session changes advance the identity without
/// discarding an unsent draft. Mock stores never read or write durable preferences.
@MainActor final class ConversationDrafts {
    struct Draft: Codable {
        var text = ""
        var session: String?
        var slashSelection = 0
        var slashDismissed: String?
        var failure: Envelope?
        var command: [String] = []
        var deliveredIDs: [String]? = nil
        var attachments: [DraftAttachment]? = nil
        var attachmentFailure: Envelope? = nil
        var attachmentCommand: [String]? = nil
        var inputs: [ConversationInput]? = nil
    }
    private let defaults: UserDefaults
    init(defaults: UserDefaults = .standard) { self.defaults = defaults }
    private var values: [String: Draft] = [:]
    private var durable = false
    func configure(durable: Bool) {
        guard self.durable != durable else { return }
        self.durable = durable
        if durable, let data = defaults.data(forKey: "conversationDrafts.v1"),
           let saved = try? JSONDecoder().decode([String: Draft].self, from: data) { values = saved }
    }
    func get(_ key: String) -> Draft { values[key] ?? Draft() }
    func put(_ value: Draft, key: String) {
        values[key] = value
        if durable, let data = try? JSONEncoder().encode(values) { defaults.set(data, forKey: "conversationDrafts.v1") }
    }
}
