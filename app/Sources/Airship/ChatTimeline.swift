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

extension ConversationInput {
    var inspectionOperationID: String? {
        operationID ?? failure?.error?.details?["operation_id"]?.string
    }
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

    var inputToInspect: ConversationInput? {
        inputs.last { $0.fenced && $0.phase != .submitting }
    }

    func inspectionQueueSelector(for input: ConversationInput, target: TermTarget, store: AirshipStore) -> String? {
        input.unitID ?? (input.session != nil && input.session == store.unitForDisplay(target)?.session_id ? target.target : nil)
    }

    func inspectionArguments(for input: ConversationInput?, target: TermTarget, store: AirshipStore) -> [String] {
        if let input {
            if let operation = input.inspectionOperationID { return ["operation", "show", operation] }
            if let selector = inspectionQueueSelector(for: input, target: target, store: store) { return ["queue", "ls", selector] }
        } else if let operation = sendFailure?.error?.details?["operation_id"]?.string {
            return ["operation", "show", operation]
        }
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
    var firstRetry = Duration.seconds(2)
    private let longestRetry = Duration.seconds(60)
    private var wanted: String?
    private var running = false
    private var pause: Task<Void, Never>?

    func request(_ key: String, _ read: @escaping @MainActor () async -> Bool) {
        guard wanted != key else { return }
        wanted = key
        pause?.cancel()
        guard !running else { return }
        running = true
        Task {
            var attempted: String?
            var retry = firstRetry
            while let current = wanted {
                if attempted != current { attempted = current; retry = firstRetry }
                let settled = await read()
                guard wanted == current else { continue }
                if settled { wanted = nil; break }
                let delay = retry
                let waiting = Task { _ = try? await Task.sleep(for: delay) }
                pause = waiting
                await waiting.value
                pause = nil
                retry = min(retry * 2, longestRetry)
            }
            running = false
        }
    }

    func stop() { wanted = nil; pause?.cancel() }
}

extension ChatSession {
    func observeRowQueue(_ row: MessageQueue, target: TermTarget) {
        let scope = key(target), listed = Set((row.messages ?? []).map(\.id))
        let delivered = (queueSnapshots[scope]?.messages ?? []).filter { $0.status == "delivered" && !listed.contains($0.id) }
        var snapshot = row
        snapshot.messages = delivered + (row.messages ?? [])
        retainQueue(snapshot, target: target, scope: scope, complete: false)
    }
    var queueComplete: Bool {
        guard let draftKey, let snapshot = queueSnapshots[draftKey] else { return true }
        return (queueReads[draftKey] ?? -1) >= (snapshot.revision ?? 0)
    }
    private func deliveryUnread(by unit: String?) -> Bool {
        guard !queueComplete else { return false }
        let snapshot = queue(nil)
        return awaitingFirstTranscript && (snapshot.revision ?? 0) > 0 || inputs.contains { input in
            input.unitID == unit && ([.accepted, .queued, .attempted, .unknown].contains(input.phase)
                || input.phase == .delivered && input.nativeEventID == nil && !input.settled && !input.placesDraft) && (input.messageID ?? input.operationID) != nil
                && (input.queueRevision ?? 0) <= (snapshot.revision ?? 0) && !(snapshot.messages ?? []).contains(where: input.matches)
        }
    }

    func readOmittedQueue(_ target: TermTarget, store: AirshipStore) {
        guard queueReadDue(target, store: store) else { omittedQueue.stop(); return }
        let revision = store.unitForDisplay(target)?.queue_revision ?? queue(nil).revision ?? 0
        omittedQueue.request([target.id, draftKey ?? "", String(revision)].joined(separator: "|")) { [weak self, weak store] in
            guard let self, let store, store.active, let current = store.terminal,
                  store.frames[current.host]?.reachable != false, store.frames[current.host]?.error == nil,
                  queueReadDue(current, store: store) else { return true }
            await inspectQueue(current, store: store)
            return store.terminal?.id != current.id || !queueReadDue(current, store: store)
        }
    }

    private func queueReadDue(_ target: TermTarget, store: AirshipStore) -> Bool {
        queueUnread(target, store: store) || deliveryUnread(by: store.unitForDisplay(target)?.unit_id)
    }

    func queueUnread(_ target: TermTarget, store: AirshipStore) -> Bool {
        guard let unit = store.unitForDisplay(target), unit.queueOmitted else { return false }
        guard let draftKey, let snapshot = queueSnapshots[draftKey] else { return true }
        return (snapshot.revision ?? 0) < (unit.queue_revision ?? 0)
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
