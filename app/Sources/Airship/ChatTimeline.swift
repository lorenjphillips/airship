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
        guard let key, !history.items.isEmpty else { return }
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
    func projectionIdentity(_ target: TermTarget, store: AirshipStore) -> String {
        let unit = store.unitForDisplay(target)
        let parts = [target.id, unit?.conversationBinding.identity ?? "", unit?.runtime ?? "", unit?.started.map { String($0) } ?? ""]
        return parts.joined(separator: "|")
    }

}
