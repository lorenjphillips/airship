import Foundation
import Observation

@MainActor @Observable final class UnitMessageDraft {
    let host: String
    let unit: Unit
    var text = "" { didSet { persist?(oldValue, text) } }
    private var persist: ((String, String) -> Void)?
    private(set) var busy = false
    private(set) var sendingText: String?
    private(set) var receipt: ConversationInput?
    private(set) var failure: Envelope?
    private(set) var inspecting = false
    init(host: String, unit: Unit) { self.host = host; self.unit = unit }
    var target: TermTarget { TermTarget(host: host, target: unit.displayName, title: unit.displayName) }
    var canSubmit: Bool { !busy && receipt?.blocksInput(to: unit.conversationBinding) != true && !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }
    var receiptLabel: String? { receipt.map { $0.label + ($0.binding.sameConversation(as: unit.conversationBinding) ? "" : " · Previous conversation") } }
    var inspectArguments: [String] {
        if let operation = receipt?.operationID { return ["operation", "show", operation] }
        if let id = unit.unit_id { return ["queue", "ls", id] }
        return ["operation", "ls", "--state", "unknown"]
    }
    var inspectCommand: String { "airship " + Shell.join(CLIArgs.full(inspectArguments, host: host)) }
    func load(store: AirshipStore) {
        guard persist == nil else { return }
        text = store.chat.messageDraft(target, unit: unit, store: store)
        persist = { [weak store, target, unit] previous, text in
            guard let store else { return }
            store.chat.saveMessageDraft(text, target: target, unit: unit, store: store, replacing: previous)
        }
        receipt = store.chat.unresolvedMessage(target, unit: unit, store: store)
        failure = receipt?.failure
    }
    func send(store: AirshipStore) async {
        guard canSubmit else { return }
        let submitted = text
        failure = nil
        guard store.canMutate(host) else {
            failure = .local("unreachable", "Host is not ready for messages", hint: "Reconnect the host and inspect its current state before sending. Your draft is preserved.")
            return
        }
        let latest = store.unit(host, unit.displayName) ?? unit
        guard latest.isTypeable, !latest.isMoving else {
            failure = .local("not_ready", "Message was not sent", hint: store.composerMessage(target, state: ComposerState(latest, reachable: true)))
            return
        }
        busy = true; sendingText = submitted
        defer { busy = false; sendingText = nil }
        let queue: MessageQueue?
        switch await store.chat.readQueueBeforeMessage(target, unit: unit, store: store) {
        case .success(let read): queue = read
        case .failure(let unread): failure = unread.envelope; return
        }
        guard let input = store.chat.beginMessage(target, text: submitted, unit: unit, store: store, queue: queue) else {
            failure = .local("not_ready", "Message was not sent", hint: "The conversation changed or another message needs inspection. Reopen this conversation before sending.")
            return
        }
        receipt = input
        if text == submitted { text = "" }
        let completed = await store.chat.completeMessage(input, target: target, store: store)
        receipt = completed; failure = completed.failure
        if completed.phase == .notAttempted && text.isEmpty && store.chat.messageDraft(target, unit: unit, store: store).isEmpty { text = submitted }
    }
    func inspect(store: AirshipStore) async {
        guard !busy, !inspecting, let receipt else { return }
        let current = store.chat.storedInput(receipt)
        if !current.fenced {
            self.receipt = current; failure = current.failure
            if text.isEmpty { text = store.chat.messageDraft(target, unit: unit, store: store) }
            return
        }
        inspecting = true
        defer { inspecting = false }
        await store.chat.inspectInput(current, target: target, store: store)
        let updated = store.chat.storedInput(current)
        self.receipt = updated; failure = updated.failure
    }
}
