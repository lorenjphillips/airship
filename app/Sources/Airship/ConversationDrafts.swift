import Foundation

struct ConversationInput: Codable, Identifiable {
    enum Phase: String, Codable {
        case submitting, accepted, queued, attempted, delivered, unknown, notAttempted, drafted, cancelled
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
    var queuedText: String?
    var queuedAttachments: [ChatAttachment]?
    var queueRevision: Int?
    var attemptObserved: Bool?
    var releasedAttemptID: String?
    var draftPlacement: Bool?
    var inChat: Bool?
    var nativeEventID: String?
    var controlReceipt: ConversationControlReceipt?
    var unitID: String?
    var launchID: String?
    var conversationRevision: UInt64?
    var draftKey: String?
    var restoresDraft: Bool?
    var phase = Phase.submitting
    var failure: Envelope?
    var transcriptEvent: String?
    var binding: ConversationBinding { ConversationBinding(unitID: unitID, launchID: launchID, revision: conversationRevision) }
    var label: String {
        switch phase {
        case .submitting: "Sending…"
        case .accepted: "Checking delivery…"
        case .queued: "Queued"
        case .attempted: "Checking delivery…"
        case .delivered: isControlled ? "Conversation cleared" : placesDraft ? "Placed in Terminal · press Return there" : "Sent"
        case .unknown: "Delivery uncertain"
        case .notAttempted: restoresDraft == false ? "Not sent" : "Not sent · draft preserved"
        case .drafted: "Placed in Terminal · press Return there"
        case .cancelled: "Cancelled before input"
        }
    }
    var placesDraft: Bool { (draftPlacement ?? Self.capturedDraftMode(command)) || phase == .drafted }
    static func capturedDraftMode(_ command: [String]) -> Bool {
        guard command.first == "send" else { return false }
        var index = 2
        while index < command.count {
            switch command[index] {
            case "--draft": return true
            case "--queue": index += 1
            case "--text", "--attach", "--attach-range", "--attachment", "--launch-id", "--conversation-revision": index += 2
            default: return false
            }
        }
        return false
    }
    var fenced: Bool { [.submitting, .accepted, .attempted, .unknown].contains(phase) }
    var isControlled: Bool { phase == .delivered && controlReceipt?.follows(session: session, revision: conversationRevision) == true }
    var settled: Bool { transcriptEvent != nil || phase == .cancelled || isControlled }
    func blocksInput(to current: ConversationBinding) -> Bool { fenced && !binding.isEarlierConversation(than: current) }
    var inputMayHaveBeenAttempted: Bool { attemptObserved == true || phase == .attempted || ["terminal_delivery_unknown", "decision_delivery_unknown", "not_submitted"].contains(failure?.code ?? "") }
    mutating func complete(_ result: Envelope) {
        guard ![.delivered, .drafted, .cancelled].contains(phase) else { return }
        if result.data?["control_receipt"] != nil {
            if let operationID, let received = result.data?["operation_id"]?.string, operationID != received { return }
            if let messageID, let received = result.data?["message_id"]?.string, messageID != received { return }
        }
        operationID = result.data?["operation_id"]?.string ?? result.error?.details?["operation_id"]?.string ?? operationID
        messageID = result.data?["message_id"]?.string ?? result.error?.details?["message_id"]?.string ?? messageID
        if result.succeeded {
            switch result.data?["result"]?.string {
            case "queued": if ![.attempted, .unknown].contains(phase) { phase = .queued }
            case "sent":
                if let raw = result.data?["control_receipt"] {
                    if !placesDraft, let receipt = raw.decode(ConversationControlReceipt.self), receipt.follows(session: session, revision: conversationRevision) {
                        controlReceipt = receipt; phase = .delivered; nativeEventID = nil; transcriptEvent = nil
                    } else { phase = .unknown }
                } else { phase = placesDraft ? .drafted : .delivered }
                attemptObserved = true
            case "drafted": draftPlacement = true; phase = .drafted; attemptObserved = true; nativeEventID = nil; transcriptEvent = nil
            case "cancelled": if !inputMayHaveBeenAttempted { phase = .cancelled }
            default: phase = .unknown
            }
            failure = phase == .unknown ? .local("operation_outcome_unknown", "Message acceptance could not be verified", hint: "Inspect the operation and queue before retrying.") : nil
        } else {
            if ["terminal_delivery_unknown", "decision_delivery_unknown", "not_submitted"].contains(result.code ?? "") { attemptObserved = true }
            phase = operationID != nil || messageID != nil || ["operation_outcome_unknown", "terminal_delivery_unknown", "decision_delivery_unknown", "not_submitted"].contains(result.code ?? "") ? .unknown : .notAttempted
            failure = result
        }
    }
    mutating func observe(_ message: QueuedMessage, revision: Int? = nil, authoritative: Bool = false) {
        guard matches(message) else { return }
        if let previous = queueRevision, let revision, revision < previous { return }
        if isControlled { return }
        if message.status == "delivered", message.control_receipt != nil {
            guard !placesDraft, let receipt = message.controlReceipt,
                  messageID == message.id || operationID != nil && operationID == message.operation,
                  conversationRevision == message.conversation_revision || conversationRevision == nil && unitID != nil,
                  session == nil || session == message.session_id else { return }
            controlReceipt = receipt; phase = .delivered; failure = nil; nativeEventID = nil; transcriptEvent = nil
        }
        let release = message.notAttemptedID
        let releasesReservation = release != nil && release != releasedAttemptID
            && revision.map { $0 > (queueRevision ?? $0) } == true
            && messageID == message.id && operationID != nil && operationID == message.operation
            && conversationRevision == message.conversation_revision && message.native_event_id == nil
            && (phase == .attempted || phase == .unknown && !inputMayHaveBeenAttempted)
            && !["terminal_delivery_unknown", "decision_delivery_unknown", "not_submitted"].contains(failure?.code ?? "")
        queueRevision = revision ?? queueRevision
        if unitID != nil, conversationRevision == nil { conversationRevision = message.conversation_revision }
        messageID = message.id; operationID = message.operation ?? operationID
        hostCreated = message.created ?? hostCreated
        session = message.session_id ?? session
        queuedText = message.text; queuedAttachments = message.attachments
        if message.draft == true { draftPlacement = true }
        nativeEventID = placesDraft ? nil : message.native_event_id ?? nativeEventID
        if placesDraft {
            transcriptEvent = nil
            if phase == .delivered { phase = .drafted; failure = nil }
        }
        guard ![.delivered, .drafted, .cancelled].contains(phase) else { return }
        switch message.status {
        case "pending":
            if releasesReservation { phase = .queued; attemptObserved = false }
            else if ![.attempted, .unknown].contains(phase) || phase == .unknown && !inputMayHaveBeenAttempted && authoritative && revision != nil && release == nil { phase = .queued }
            if phase == .queued { releasedAttemptID = release ?? releasedAttemptID }
        case "delivering":
            releasedAttemptID = release ?? releasedAttemptID
            if phase != .unknown { phase = .attempted }
        case "delivered": attemptObserved = true; phase = placesDraft ? .drafted : .delivered
        case "delivery_unknown": attemptObserved = true; phase = .unknown
        default: return
        }
        if !fenced { failure = nil }
    }
    func matches(_ message: QueuedMessage) -> Bool {
        if let revision = conversationRevision, let received = message.conversation_revision, revision != received { return false }
        if let messageID, message.id != messageID { return false }
        if let operationID, let received = message.operation, operationID != received { return false }
        return message.id == messageID || operationID != nil && message.operation == operationID
    }
    static func retained(_ inputs: [Self]) -> [Self] {
        let settled = Set(inputs.filter(\.settled).suffix(100).map(\.id))
        return inputs.filter { !$0.settled || settled.contains($0.id) }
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
        var boundSession: String? = nil
        var binding: ConversationBinding? = nil
        var title: String? = nil
    }
    struct Recovery: Identifiable {
        let id: String
        let draft: Draft
        var host: String { String(id.prefix { $0 != "|" }) }
        var title: String { draft.title ?? "Previous conversation" }
        func canRecover(on host: String) -> Bool { self.host == host || (draft.attachments ?? []).isEmpty }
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
    func recoverable(excluding key: String?) -> [Recovery] {
        values.compactMap { id, draft in
            id != key && (!draft.text.isEmpty || !(draft.attachments ?? []).isEmpty) ? Recovery(id: id, draft: draft) : nil
        }.sorted { ($0.host, $0.title, $0.id) < ($1.host, $1.title, $1.id) }
    }
    func recover(_ entry: Recovery, into key: String) -> Bool {
        guard entry.id != key, var source = values[entry.id], var destination = values[key],
              source.text == entry.draft.text, source.attachments == entry.draft.attachments,
              entry.canRecover(on: String(key.prefix { $0 != "|" })),
              destination.text.isEmpty, (destination.attachments ?? []).isEmpty else { return false }
        destination.text = source.text; destination.attachments = source.attachments
        destination.attachmentFailure = nil; destination.attachmentCommand = []
        source.text = ""; source.attachments = []; source.attachmentFailure = nil; source.attachmentCommand = []
        var updated = values; updated[entry.id] = source; updated[key] = destination
        guard let encoded = try? JSONEncoder().encode(updated) else { return false }
        if durable { defaults.set(encoded, forKey: "conversationDrafts.v1") }
        values = updated
        return true
    }
    func migrate(_ legacy: String, to key: String, unitID: String?) -> String {
        guard legacy != key, values[key] == nil, let saved = values[legacy] else { return key }
        if (saved.inputs ?? []).contains(where: { $0.unitID == nil || $0.unitID != unitID }) { return legacy }
        values[key] = saved; values.removeValue(forKey: legacy)
        if durable, let data = try? JSONEncoder().encode(values) { defaults.set(data, forKey: "conversationDrafts.v1") }
        return key
    }
    func put(_ value: Draft, key: String, consumingTextFrom source: String? = nil, matchingText: String? = nil) {
        var saved = value
        if let inputs = saved.inputs { saved.inputs = ConversationInput.retained(inputs) }
        if let source, source != key, var draft = values[source], draft.text == matchingText, (draft.attachments ?? []).isEmpty {
            draft.text = ""; values[source] = draft
        }
        values[key] = saved
        if durable, let data = try? JSONEncoder().encode(values) { defaults.set(data, forKey: "conversationDrafts.v1") }
    }
}
