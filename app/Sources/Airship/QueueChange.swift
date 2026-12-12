import Foundation

struct QueueChange: Equatable {
    enum Retry: Equatable { case again(QueueChange), done, refused(Envelope) }
    var action: String
    var selector: String
    var message: QueuedMessage?
    var order: [String] = []
    var text = ""
    var revision: Int

    var arguments: [String] {
        ["queue", action, selector] + (action == "reorder" ? order : [message?.id ?? ""])
            + ["--revision", String(revision)] + (action == "edit" ? ["--text", text] : [])
    }

    func retry(after failure: Envelope, on fresh: MessageQueue, editable: (QueuedMessage) -> Bool = { _ in true }) -> Retry {
        guard failure.code == "queue_changed" else { return .refused(failure) }
        var next = self
        next.revision = fresh.revision ?? 0
        let rows = fresh.messages ?? []
        func refused(_ code: String, _ message: String) -> Retry {
            .refused(.local(code, message, hint: "The queue now shows its current state."))
        }
        switch action {
        case "reorder":
            let pending = rows.filter { $0.status == "pending" }.map(\.id)
            guard pending.count == order.count, Set(pending) == Set(order) else {
                return refused("queue_changed", "The queued messages changed before the move applied.")
            }
            return .again(next)
        case "cancel":
            guard let message else { return .refused(failure) }
            guard let row = rows.first(where: { $0.id == message.id }) else { return .done }
            if row.status == message.status, row.status != "delivered" { return .again(next) }
            return row.status == "delivered"
                ? refused("queue_message_not_found", "That message was already sent.")
                : refused("queue_delivering", "That message is being sent and can no longer be removed.")
        case "edit":
            guard let message else { return .refused(failure) }
            guard let row = rows.first(where: { $0.id == message.id }) else {
                return refused("queue_message_not_found", "That message is no longer queued.")
            }
            guard row.status == "pending", editable(row) else {
                return refused("queue_delivering", "That message is being sent and can no longer be edited.")
            }
            return .again(next)
        default: return .refused(failure)
        }
    }
}

extension CLIError {
    private static let sentences = [
        "queue_changed": "The queue changed before this action applied.",
        "queue_delivering": "That message is already being delivered.",
        "queue_message_not_found": "That message is no longer queued.",
        "queue_full": "The queue is full. Let some messages deliver first.",
        "outbox_full": "Too many messages are waiting. Let some deliver first.",
        "busy": "The agent is busy. Try again in a moment.",
        "timeout": "Timed out waiting for the agent.",
        "unit_not_found": "That session no longer exists.",
        "unit_moving": "That session is moving to another host.",
        "not_submitted": "The message was not submitted.",
        "content_too_large": "The message is too large.",
        "operator_only": "Only the operator can do this.",
        "store_busy": "Airship is busy. Try again in a moment.",
    ]

    private var readableMessage: String? {
        guard let message = message?.trimmingCharacters(in: .whitespacesAndNewlines), !message.isEmpty else { return nil }
        if message.contains("(\"") || message.contains("\")") || message.contains("::") { return nil }
        if message.range(of: #"^[A-Za-z0-9_]+(\(.*\))?$"#, options: .regularExpression) != nil { return nil }
        return message
    }

    func sentence(_ fallback: String) -> String {
        readableMessage ?? code.flatMap { Self.sentences[$0] } ?? fallback
    }
}

extension Envelope {
    func sendHint(uncertain: Bool) -> String {
        error?.hint ?? (uncertain ? "Check delivery before trying again." : "Your draft is preserved. Try again when the unit is ready.")
    }
    func sentence(_ fallback: String) -> String { error?.sentence(fallback) ?? fallback }
}

extension QueuedMessage {
    enum QueueState: Equatable { case queued, sending, uncertain, placed, kept, attention, other }

    func queueState(current: Bool) -> QueueState {
        if status == "delivery_unknown" { return .uncertain }
        if !current { return .kept }
        if error != nil { return .attention }
        return switch status {
        case "pending": .queued
        case "delivering": .sending
        case "delivered": draft == true ? .placed : .other
        default: .other
        }
    }

    func waitReason(unit: Unit?, ahead: Int, current: Bool) -> String {
        switch queueState(current: current) {
        case .uncertain: return "Delivery was not confirmed; it is not sent again"
        case .attention: return error?.code?.hasPrefix("attachment") == true ? "Waits for a missing attachment" : "Waits for you to check it"
        case .kept: return status == "pending" ? "Kept from the previous conversation; not sent" : "From the previous conversation"
        case .sending: return "Sending now"
        case .placed: return "Placed in Terminal; press Return there"
        case .other: return deliveryLabel
        case .queued: break
        }
        if ahead > 0 { return ahead == 1 ? "Waits for the message ahead of it" : "Waits for \(ahead) messages ahead of it" }
        if unit?.blocked?.kind == "limit" { return "Waits for the usage limit to reset" }
        if unit?.blocked != nil { return "Waits for you to answer the agent" }
        switch unit?.activity ?? "" {
        case "needs_you", "asked": return "Waits for you to answer the agent"
        case "working", "running": return "Waits for the current turn to finish"
        case "starting": return "Waits for the agent to start"
        case "moving": return "Waits for the move to finish"
        case "stopped", "done", "failed": return "Waits for the session to start again"
        default: return "Sends at the next ready point"
        }
    }
}
