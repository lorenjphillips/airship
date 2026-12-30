import Foundation

final class QueueProjection {
    struct Key: Equatable {
        let scope: String?
        let revision: Int?
        let conversation: UInt64?
        let session: String?
        let editing: Bool
    }

    let revision: Int?
    let inline: QueuedMessage?
    let inputs: [ConversationInput]
    let messages: [QueuedMessage]
    let pending: [QueuedMessage]
    let hasQueuedInput: Bool
    let summary: QueueSummary

    init(snapshot: MessageQueue, inputs: [ConversationInput], key: Key) {
        revision = snapshot.revision
        let messages = snapshot.messages ?? []
        let unsettled = inputs.map { !$0.settled }
        let placements = inputs.map(\.placesDraft)
        hasQueuedInput = inputs.indices.contains { unsettled[$0] && inputs[$0].phase == .queued }
        var byID: [String: [Int]] = [:], byOperation: [String: [Int]] = [:]
        for (index, input) in inputs.enumerated() {
            if let id = input.messageID { byID[id, default: []].append(index) }
            else if let operation = input.operationID { byOperation[operation, default: []].append(index) }
        }
        var firstMatch = [Int?](repeating: nil, count: inputs.count)
        let matches = messages.enumerated().map { index, message in
            let candidates = (byID[message.id] ?? []) + (message.operation.flatMap { byOperation[$0] } ?? [])
            let matched = candidates.filter { inputs[$0].matches(message) }
            for input in matched where firstMatch[input] == nil { firstMatch[input] = index }
            return matched
        }
        let queued = messages.indices.filter { messages[$0].status != "delivered" }
        let inline = queued.count == 1 && !key.editing ? queued.first.flatMap { index -> QueuedMessage? in
            let message = messages[index]
            guard message.status == "pending" || message.status == "delivering", message.error == nil,
                  let revision = message.conversation_revision, revision == key.conversation,
                  message.draft != true, !matches[index].contains(where: { placements[$0] }),
                  matches[index].contains(where: { unsettled[$0] && inputs[$0].failure == nil }) else { return nil }
            return message
        } : nil
        self.inline = inline
        let shown = inputs.indices.map { index in
            guard unsettled[index] else { return false }
            guard let match = firstMatch[index] else { return true }
            let message = messages[match]
            return message.id == inline?.id || message.status == "delivered" && message.draft != true && !placements[index]
        }
        self.inputs = inputs.indices.filter { shown[$0] }.map { inputs[$0] }
        let visible = messages.enumerated().compactMap { index, message -> QueuedMessage? in
            guard !message.id.isEmpty, !matches[index].contains(where: { shown[$0] }) else { return nil }
            var projected = message
            if matches[index].contains(where: { placements[$0] }) { projected.draft = true }
            if message.status != "delivered" { return projected }
            guard projected.draft == true else { return nil }
            if let session = message.session_id, let current = key.session, session != current { return nil }
            return projected
        }
        self.messages = visible
        pending = messages.filter { $0.status == "pending" }
        summary = QueueSummary(visible: visible, inline: inline) { $0.conversation_revision == key.conversation }
    }
}

@MainActor extension ChatSession {
    func inputLabel(_ input: ConversationInput) -> String {
        input.binding.sameConversation(as: draftBinding) ? input.label : input.label + " · Previous conversation"
    }
    func isCurrentConversation(_ message: QueuedMessage) -> Bool {
        message.conversation_revision == draftBinding.revision
    }
    func queue(_ unit: Unit?) -> MessageQueue {
        queueSnapshot(unit) ?? MessageQueue()
    }
    private func queueSnapshot(_ unit: Unit?) -> MessageQueue? {
        guard let draftKey, let snapshot = queueSnapshots[draftKey] else { return nil }
        if let unit {
            guard unit.unit_id == draftBinding.unitID, snapshot.belongs(to: unit.displayName) else { return nil }
        }
        return snapshot
    }
    func queueProjection(_ unit: Unit?) -> QueueProjection {
        let snapshot = queueSnapshot(unit), inputs = self.inputs
        let key = QueueProjection.Key(scope: snapshot == nil ? nil : draftKey, revision: snapshot?.revision,
                                      conversation: draftBinding.revision, session: unit?.session_id, editing: editingMessage != nil)
        if let cachedQueueProjection, cachedQueueProjection.key == key { return cachedQueueProjection.value }
        let projection = QueueProjection(snapshot: snapshot ?? MessageQueue(), inputs: inputs, key: key)
        cachedQueueProjection = (key, projection)
        return projection
    }
}
