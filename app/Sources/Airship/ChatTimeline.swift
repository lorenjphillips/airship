import Foundation
import Observation

@MainActor @Observable final class ChatTimeline {
    private(set) var history = ChatHistory()
    private var cache = InactiveChatCache()
    private var key: String?

    func activate(_ target: TermTarget, unit: Unit?) -> Bool {
        let binding = unit?.conversationBinding ?? ConversationBinding()
        let next = [target.host, binding.unitID ?? target.target, binding.revision.map(String.init) ?? "", unit?.runtime ?? ""].joined(separator: "|")
        guard key != next else { return false }
        let restored = cache.take(next)
        if let key { cache.retain(history, for: key) }
        history = restored ?? ChatHistory()
        key = next
        return true
    }

    func invalidate(retaining: Bool) {
        if retaining, let key { cache.retain(history, for: key) }
        history = ChatHistory(); key = nil
    }
}

struct InterruptFeedback {
    let id = UUID()
    let revision: Int
    var text: String?
}

@MainActor extension ChatSession {
    var interruptNotice: String? {
        guard let feedback = interruptFeedback, contextSession == nil,
              feedback.revision == history.revision, history.pending == 0 else { return nil }
        return feedback.text
    }

    func interrupt(_ target: TermTarget, store: AirshipStore) {
        guard store.canCompose(target), contextSession == nil, !interrupting, store.terminal?.id == target.id else { return }
        let selector = requestTarget(target, store: store)
        let request = InterruptFeedback(revision: history.revision)
        interrupting = true; interruptFailure = nil; interruptFeedback = request
        Task {
            let result = await store.cli.run(["interrupt", selector], host: target.host)
            interrupting = false; store.refresh()
            guard interruptFeedback?.id == request.id, store.terminal?.id == target.id else { return }
            guard result.succeeded else { interruptFailure = result; return }
            switch result.data?["result"]?.string {
            case "not_working": interruptFeedback?.text = "Turn already finished"
            case "interrupted": interruptFeedback?.text = "Turn interrupted"
            default: break
            }
        }
    }

    func startingPrompt(_ unit: Unit?) -> LaunchPrompt? {
        guard contextSession == nil, let prompt = history.launchPrompt, prompt.binding == unit?.conversationBinding else { return nil }
        return prompt
    }

    func inspectionArguments() -> [String] {
        if let operation = inputs.last(where: \.fenced)?.operationID ?? sendFailure?.error?.details?["operation_id"]?.string { return ["operation", "show", operation] }
        if let unit = inputs.last(where: \.fenced)?.unitID { return ["queue", "ls", unit] }
        return ["operation", "ls", "--state", "unknown"]
    }
    func isDraftPlacement(_ message: QueuedMessage) -> Bool {
        message.draft == true || inputs.contains { $0.matches(message) && $0.placesDraft }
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

@MainActor final class OmittedQueueReads {
    private var running = false
    private var again = false

    func request(_ read: @escaping @MainActor () async -> Void) {
        again = true
        guard !running else { return }
        running = true
        Task {
            while again { again = false; await read() }
            running = false
        }
    }
}

extension ChatSession {
    func readOmittedQueue(_ target: TermTarget, store: AirshipStore) {
        guard store.unitForDisplay(target)?.queueOmitted == true else { return }
        omittedQueue.request { [weak self, weak store] in
            guard let self, let store, store.active, let current = store.terminal,
                  store.unitForDisplay(current)?.queueOmitted == true else { return }
            await inspectQueue(current, store: store)
        }
    }

    func queueUnread(_ target: TermTarget, store: AirshipStore) -> Bool {
        guard store.unitForDisplay(target)?.queueOmitted == true else { return false }
        return draftKey.map { queueSnapshots[$0] == nil } ?? true
    }

    func readQueueBeforeMessage(_ target: TermTarget, unit: Unit, store: AirshipStore) async -> Result<MessageQueue?, OmittedQueueFailure> {
        guard (store.unit(target.host, target.target) ?? unit).queueOmitted else { return .success(nil) }
        let result = await store.cli.run(["queue", "ls", unit.commandTarget], host: target.host)
        guard result.succeeded, let queue = result.data(as: MessageQueue.self), queue.belongs(to: target.target) else {
            return .failure(OmittedQueueFailure(envelope: result.queueReadFailure))
        }
        return .success(queue)
    }
}

struct OmittedQueueFailure: Error { let envelope: Envelope }

extension Envelope {
    var queueReadFailure: Envelope {
        succeeded ? .local("invalid_queue", "Could not verify the queue for this thread.", hint: "Refresh the queue and try again.") : self
    }
}
