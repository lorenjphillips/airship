import Foundation
import Observation

@MainActor @Observable final class ChatTimeline {
    private(set) var history = ChatHistory()
    private var histories: [String: ChatHistory] = [:]
    private var order: [String] = []
    private var key: String?

    func activate(_ target: TermTarget, unit: Unit?) -> Bool {
        let binding = unit?.conversationBinding ?? ConversationBinding()
        let next = [target.host, binding.unitID ?? target.target, binding.revision.map(String.init) ?? "", unit?.runtime ?? ""].joined(separator: "|")
        guard key != next else { return false }
        retain()
        history = histories.removeValue(forKey: next) ?? ChatHistory()
        order.removeAll { $0 == next }
        key = next
        return true
    }

    func invalidate(retaining: Bool) {
        if retaining { retain() }
        history = ChatHistory(); key = nil
    }

    private func retain() {
        guard let key, !history.items.isEmpty || history.launchPrompt != nil else { return }
        histories[key] = history
        order.removeAll { $0 == key }
        order.append(key)
        while order.count > 8 || histories.values.reduce(0, { $0 + $1.items.count }) > 3200
            || histories.values.reduce(0, { $0 + $1.byteCount }) > 16 * 1_048_576 {
            guard !order.isEmpty else { break }
            histories.removeValue(forKey: order.removeFirst())
        }
    }
}

@MainActor extension ChatSession {
    func startingPrompt(_ unit: Unit?) -> LaunchPrompt? {
        guard contextSession == nil, let prompt = history.launchPrompt, prompt.binding == unit?.conversationBinding else { return nil }
        return prompt
    }

    func inlineMessage(_ unit: Unit?) -> QueuedMessage? {
        let queued = (queue(unit).messages ?? []).filter { $0.status != "delivered" }
        guard queued.count == 1, let message = queued.first, editingMessage == nil,
              message.status == "pending" || message.status == "delivering", message.error == nil,
              message.conversation_revision != nil, isCurrentConversation(message), !isDraftPlacement(message),
              inputs.contains(where: { !$0.settled && $0.failure == nil && $0.matches(message) }) else { return nil }
        return message
    }

    func visibleInputs(_ unit: Unit?) -> [ConversationInput] {
        let messages = queue(unit).messages ?? []
        let inline = inlineMessage(unit)
        return inputs.filter { input in
            guard !input.settled else { return false }
            guard let message = messages.first(where: { input.matches($0) }) else { return true }
            return message.id == inline?.id || message.status == "delivered" && message.draft != true && !input.placesDraft
        }
    }
    func visibleQueueMessages(_ unit: Unit?) -> [QueuedMessage] {
        let shown = visibleInputs(unit)
        return (queue(unit).messages ?? []).map { message in
            var projected = message
            if isDraftPlacement(message) { projected.draft = true }
            return projected
        }.filter { message in
            guard !message.id.isEmpty else { return false }
            if shown.contains(where: { $0.matches(message) }) { return false }
            if message.status != "delivered" { return true }
            if message.draft != true { return false }
            if let session = message.session_id, let current = unit?.session_id, session != current { return false }
            return true
        }
    }

    func projectionIdentity(_ target: TermTarget, store: AirshipStore) -> String {
        let unit = store.unitForDisplay(target)
        let parts = [target.id, unit?.conversationBinding.identity ?? "", unit?.runtime ?? "", unit?.started.map { String($0) } ?? ""]
        return parts.joined(separator: "|")
    }

}
