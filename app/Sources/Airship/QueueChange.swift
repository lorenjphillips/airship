import Foundation

struct QueueChange: Equatable {
    enum Retry: Equatable { case again(QueueChange), done, refused(Envelope), conflict(Envelope) }
    var action: String
    var selector: String
    var message: QueuedMessage?
    var order: [String] = []
    var originalOrder: [String] = []
    var text = ""
    var revision: Int

    var arguments: [String] {
        ["queue", action, selector] + (action == "reorder" ? order : [message?.id ?? ""])
            + ["--revision", String(revision)] + (action == "edit" ? ["--text", text] : [])
    }

    func retry(after failure: Envelope, on fresh: MessageQueue, current: (QueuedMessage) -> Bool = { _ in true }) -> Retry {
        guard failure.code == "queue_changed" else { return .refused(failure) }
        var next = self
        next.revision = fresh.revision ?? 0
        let rows = fresh.messages ?? []
        func refused(_ code: String, _ message: String, hint: String = "The queue now shows its current state.") -> Retry {
            .refused(.local(code, message, hint: hint))
        }
        switch action {
        case "reorder":
            let pending = rows.filter { $0.status == "pending" }.map(\.id)
            guard pending.count == order.count, Set(pending) == Set(order) else {
                return refused("queue_changed", "The queued messages changed before the move applied")
            }
            guard pending == originalOrder else {
                return .conflict(.local("queue_changed", "The queue was reordered somewhere else", hint: "Review the refreshed queue before moving messages again."))
            }
            return .again(next)
        case "cancel":
            guard let message else { return .refused(failure) }
            guard let row = rows.first(where: { $0.id == message.id }) else { return .done }
            if row.status == message.status, row.status != "delivered" { return .again(next) }
            return row.status == "delivered"
                ? refused("queue_message_not_found", "That message was already sent")
                : refused("queue_delivering", "That message is being sent and can no longer be removed")
        case "edit":
            guard let message else { return .refused(failure) }
            guard let row = rows.first(where: { $0.id == message.id }) else {
                return refused("queue_message_not_found", "That message is no longer queued")
            }
            guard row.status == "pending" else {
                return refused("queue_delivering", "That message is being sent and can no longer be edited")
            }
            guard current(row) else {
                return refused("queue_changed", "That message belongs to a previous conversation and can no longer be edited")
            }
            if row.text == text { return .done }
            guard row.text == message.text else {
                return .conflict(.local("queue_changed", "That message was edited somewhere else", hint: "The queue now shows the other edit. Save again to replace it with yours."))
            }
            return .again(next)
        default: return .refused(failure)
        }
    }
}

extension QueueChange {
    @MainActor func reportAway(_ failure: Envelope, target: TermTarget, store: AirshipStore) {
        store.setToast(Toast(message: failure.sentence("Could not change the queue"), hint: "In " + target.title + (action == "edit" ? ". Your text is still in the queue editor there." : ". Open that session to check its queue."),
                             command: "airship " + Shell.join(CLIArgs.full(arguments, host: target.host)), error: true))
    }
}

struct QueueEdit: Equatable {
    var message: QueuedMessage
    var text: String
    var revision: Int?
}

extension ChatSession {
    var queueEditDirty: Bool {
        editingMessage.map { queueEditText != $0.text } ?? false
    }

    func beginQueueEdit(_ message: QueuedMessage, revision: Int?) {
        guard !queueBusy, !queueEditDirty else { return }
        openEdit = QueueEdit(message: message, text: message.text, revision: revision)
    }

    func cancelQueueEdit() { openEdit = nil }

    private var openEdit: QueueEdit? {
        get { editingMessage.map { QueueEdit(message: $0, text: queueEditText, revision: queueEditRevision) } }
        set { editingMessage = newValue?.message; queueEditText = newValue?.text ?? ""; queueEditRevision = newValue?.revision }
    }

    func switchEdit(to next: String, legacy: String) {
        if let draftKey { queueEdits[draftKey] = openEdit }
        let migrated = next == legacy ? nil : queueEdits.removeValue(forKey: legacy)
        openEdit = queueEdits.removeValue(forKey: next) ?? migrated
    }

    private func updateEdit(of message: QueuedMessage?, scope: String, _ change: (QueueEdit) -> QueueEdit?) {
        let open = draftKey == scope
        guard let message, let edit = open ? openEdit : queueEdits[scope], edit.message.id == message.id else { return }
        if open { openEdit = change(edit) } else { queueEdits[scope] = change(edit) }
    }

    func rebaseEdit(of message: QueuedMessage?, onto latest: MessageQueue?, scope: String, conflictShown: Bool) {
        updateEdit(of: message, scope: scope) { edit in
            guard let latest, let row = latest.messages?.first(where: { $0.id == edit.message.id }),
                  conflictShown || row.text == edit.message.text else { return edit }
            return QueueEdit(message: row, text: edit.text, revision: latest.revision)
        }
    }

    func closeEdit(of message: QueuedMessage?, scope: String) {
        updateEdit(of: message, scope: scope) { _ in nil }
    }
}

extension CLIError {
    private static let sentences = [
        "queue_changed": "The queue changed before this action applied",
        "queue_delivering": "That message is already being delivered",
        "queue_message_not_found": "That message is no longer queued",
        "queue_full": "The queue is full; let some messages deliver first",
        "outbox_full": "Too many messages are waiting; let some deliver first",
        "busy": "The agent is busy; try again in a moment",
        "timeout": "Timed out waiting for the agent",
        "unit_not_found": "That session no longer exists",
        "unit_moving": "That session is moving to another host",
        "not_submitted": "The message was not submitted",
        "content_too_large": "The message is too large",
        "operator_only": "Only the operator can do this",
        "store_busy": "Airship is busy; try again in a moment",
    ]

    private var readableMessage: String? {
        guard let message = message?.trimmingCharacters(in: .whitespacesAndNewlines), !message.isEmpty else { return nil }
        let debugForm = #"(?s)^[A-Za-z0-9_]+(::[A-Za-z0-9_]+)*(\(.*\)| \{.*\})?$|\b[A-Z][A-Za-z0-9]*\("|\b(?![0-9A-Fa-f]{1,4}::[0-9A-Fa-f]{1,4}\b)[A-Za-z_]\w*::[A-Za-z_]\w*"#
        if message.range(of: debugForm, options: .regularExpression) != nil { return nil }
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
    static let dismissHelp = "Dismissing this entry stops delivery checks and leaves Terminal text untouched."

    enum QueueState: Equatable { case queued, sending, uncertain, placed, kept, attention, other, draft, placing }

    func queueState(current: Bool) -> QueueState {
        if status == "delivery_unknown" { return .uncertain }
        if !current { return .kept }
        switch status {
        case "pending":
            if error != nil && notAttemptedID == nil { return .attention }
            return draft == true ? .draft : .queued
        case "delivering":
            if error != nil { return .attention }
            return draft == true ? .placing : .sending
        case "delivered": return draft == true ? .placed : .other
        default: return error == nil ? .other : .attention
        }
    }

    func waitReason(unit: Unit?, ahead: Int, current: Bool, available: Bool = true) -> String {
        switch queueState(current: current) {
        case .uncertain:
            return "Delivery is unconfirmed. Airship won’t retry. Pasted text may still be in Terminal. Check Terminal before sending again. \(Self.dismissHelp)"
        case .attention: return error?.code?.hasPrefix("attachment") == true ? "Check the attachment" : "Waits for you to check it"
        case .kept: return status == "pending" ? "Previous conversation · held without sending" : "From the previous conversation"
        case .sending: return "Sending now"
        case .placed: return "Draft in Terminal · press Return there"
        case .other: return deliveryLabel
        case .placing: return "Placing draft in Terminal"
        case .queued, .draft: break
        }
        guard available, let unit else { return "Session unavailable · showing saved queue" }
        if ahead > 0 { return ahead == 1 ? "Waits for the message ahead of it" : "Waits for \(ahead) messages ahead of it" }
        if unit.blocked?.kind == "limit" { return "Waits for the usage limit to reset" }
        if unit.blocked?.kind == "input_held" { return "Held · submit or clear the text in Terminal" }
        if unit.blocked != nil { return "Waits for you to answer the agent" }
        switch unit.activity {
        case "needs_you", "asked": return "Waits for you to answer the agent"
        case "working", "running": return "Agent busy · waits for this turn to finish"
        case "starting": return "Waits for the agent to start"
        case "moving": return "Waits for the move to finish"
        case "refreshing": return "Waits for context refresh to finish"
        case "stopped", "done", "failed", "shell": return "Session unavailable · waits for restart"
        case "idle":
            if notAttemptedID != nil { return "Waiting for input readiness · no input attempted" }
            return draft == true ? "Waits to place a draft in Terminal" : "Sends at the next ready point"
        default: return "Session readiness unknown"
        }
    }
}

struct QueueSummary {
    typealias State = QueuedMessage.QueueState
    private var counts: [State: Int] = [:]
    private var positions: [String: Int] = [:]

    init(visible: [QueuedMessage], inline: QueuedMessage?, current: (QueuedMessage) -> Bool) {
        var ahead = 0
        for message in visible + [inline].compactMap({ $0 }) where !message.id.isEmpty {
            let isCurrent = current(message)
            let state = message.queueState(current: isCurrent)
            counts[state, default: 0] += 1
            if state == .queued || state == .draft { positions[message.id] = ahead }
            if (isCurrent && message.status == "pending") || state == .sending || state == .placing { ahead += 1 }
        }
    }

    func ahead(of message: QueuedMessage) -> Int { positions[message.id] ?? 0 }

    var label: String {
        var parts = ["\(counts[.queued, default: 0]) waiting"]
        let labels: [(State, String)] = [
            (.sending, "sending"), (.kept, "held"), (.uncertain, "uncertain"),
            (.attention, "for review"), (.draft, "awaiting placement"),
            (.placing, "placing"), (.placed, "placed in Terminal"), (.other, "unknown")
        ]
        for (state, label) in labels {
            if let count = counts[state] { parts.append("\(count) \(label)") }
        }
        return parts.joined(separator: " · ")
    }
}
