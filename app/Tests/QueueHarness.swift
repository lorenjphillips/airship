import Foundation

@MainActor private final class QueueRunner: CLIRunner {
    nonisolated let path: String? = nil
    var calls: [[String]] = []
    var replies: [Envelope] = []
    var onList: () -> Void = {}
    func run(_ args: [String], host: String?, timeout: TimeInterval?) async -> Envelope {
        guard args.first == "queue" || args.first == "operation" else { return .success() }
        calls.append(args)
        if args.starts(with: ["queue", "ls"]) { onList() }
        return replies.isEmpty ? .success() : replies.removeFirst()
    }
    nonisolated func spawnDetached(_ args: [String], host: String?, log: String) -> Envelope { preconditionFailure("No detached process") }
}

@main struct QueueHarness {
    static func row(_ id: String, _ status: String = "pending", revision: UInt64? = nil) -> QueuedMessage {
        QueuedMessage(id: id, text: "Synthetic " + id, status: status, conversation_revision: revision)
    }

    static func retries() {
        let stale = Envelope.local("queue_changed", "DeliveryCode(\"queue_changed\")")
        let first = row("first"), second = row("second")
        let cancel = QueueChange(action: "cancel", selector: "unit", message: first, revision: 3)
        precondition(cancel.arguments == ["queue", "cancel", "unit", "first", "--revision", "3"])
        var expected = cancel; expected.revision = 9
        precondition(cancel.retry(after: stale, on: MessageQueue(revision: 9, messages: [first, second])) == .again(expected), "Cancel retries against the fresh revision while the message is queued")
        precondition(cancel.retry(after: stale, on: MessageQueue(revision: 9, messages: [second])) == .done, "Cancelling a message that already left the queue is complete")
        for status in ["delivering", "delivered", "delivery_unknown"] {
            guard case .refused(let refusal) = cancel.retry(after: stale, on: MessageQueue(revision: 9, messages: [row("first", status)])) else { preconditionFailure("Cancel does not retry a " + status + " message") }
            precondition(refusal.error?.message?.contains("(") == false && refusal.error?.message?.hasPrefix("That message") == true)
        }
        let dismiss = QueueChange(action: "cancel", selector: "unit", message: row("first", "delivery_unknown"), revision: 3)
        guard case .again = dismiss.retry(after: stale, on: MessageQueue(revision: 9, messages: [row("first", "delivery_unknown")])) else { preconditionFailure("Dismiss retries while the entry is unchanged") }
        precondition(cancel.retry(after: .local("busy", "Busy"), on: MessageQueue(revision: 9, messages: [first])) == .refused(.local("busy", "Busy")), "Only a changed queue is retried")

        let edit = QueueChange(action: "edit", selector: "unit", message: first, text: "Edited", revision: 3)
        precondition(edit.arguments == ["queue", "edit", "unit", "first", "--revision", "3", "--text", "Edited"])
        guard case .again(let edited) = edit.retry(after: stale, on: MessageQueue(revision: 5, messages: [first])) else { preconditionFailure("Edit retries while the message is pending") }
        precondition(edited.revision == 5 && edited.text == "Edited")
        for queue in [MessageQueue(revision: 5, messages: [row("first", "delivering")]), MessageQueue(revision: 5, messages: [second])] {
            guard case .refused = edit.retry(after: stale, on: queue) else { preconditionFailure("Edit does not retry a message that is no longer editable") }
        }
        guard case .refused = edit.retry(after: stale, on: MessageQueue(revision: 5, messages: [first]), current: { _ in false }) else { preconditionFailure("Edit respects the conversation gate") }
        var overwritten = first; overwritten.text = "Another client's text"
        guard case .conflict(let conflict) = edit.retry(after: stale, on: MessageQueue(revision: 5, messages: [overwritten])) else { preconditionFailure("Edit never overwrites text the user has not seen") }
        precondition(conflict.code == "queue_changed")
        overwritten.text = "Edited"
        precondition(edit.retry(after: stale, on: MessageQueue(revision: 5, messages: [overwritten])) == .done, "An edit already in the queue is not a conflict")

        let reorder = QueueChange(action: "reorder", selector: "unit", order: ["second", "first"], originalOrder: ["first", "second"], revision: 3)
        precondition(reorder.arguments == ["queue", "reorder", "unit", "second", "first", "--revision", "3"])
        guard case .again(let moved) = reorder.retry(after: stale, on: MessageQueue(revision: 6, messages: [row("sent", "delivered"), first, second])) else { preconditionFailure("Reorder retries while the pending sequence is unchanged") }
        precondition(moved.revision == 6 && moved.order == ["second", "first"])
        guard case .conflict = reorder.retry(after: stale, on: MessageQueue(revision: 6, messages: [second, first])) else {
            preconditionFailure("Reorder reports the concurrent move even when it produced the requested order")
        }
        for messages in [[first], [first, second, row("third")], [first, row("third")], [first, row("second", "delivering")]] {
            guard case .refused(let refusal) = reorder.retry(after: stale, on: MessageQueue(revision: 6, messages: messages)) else { preconditionFailure("Reorder does not retry a different set of messages") }
            precondition(refusal.code == "queue_changed" && refusal.error?.hint != nil)
        }
        precondition(QueueChange(action: "remove", selector: "unit", revision: 1).retry(after: stale, on: MessageQueue(revision: 2)) == .refused(stale), "Unknown actions are never repeated")
    }

    static func sentences() {
        precondition(Envelope.local("queue_changed", "DeliveryCode(\"queue_changed\")").sentence("Could not change the queue") == "The queue changed before this action applied")
        precondition(Envelope.local("unlisted", "DeliveryCode(\"unlisted\")").sentence("Could not change the queue") == "Could not change the queue")
        precondition(Envelope.local("internal", "RevisionChanged").sentence("Message was not sent") == "Message was not sent")
        precondition(Envelope.local("busy", "storage::Error::StoreBusy").sentence("Message was not sent") == "The agent is busy; try again in a moment")
        precondition(Envelope.local("busy", "The agent is finishing a turn (about 10 s)").sentence("Message was not sent") == "The agent is finishing a turn (about 10 s)")
        precondition(Envelope.local("queue_changed", "  ").sentence("Fallback") == "The queue changed before this action applied")
        for readable in ["ssh: connect to host fe80::1 port 22: Connection refused", "ssh: connect to host 2001:db8::dead:beef port 22: Connection refused", "unknown flag (\"--revison\"); did you mean --revision"] {
            precondition(Envelope.local("internal", readable).sentence("Fallback") == readable)
        }
        for debug in ["Request failed: DeliveryCode(\"queue_changed\")", "Failure { code: 1 }", "storage::Error::Paths(OwnerBusy)", "Request failed: storage::Error::Paths(OwnerBusy)"] {
            precondition(Envelope.local("internal", debug).sentence("Fallback") == "Fallback")
        }
        precondition(Envelope(ok: false).sentence("Fallback") == "Fallback" && CLIError().sentence("Fallback") == "Fallback")
    }

    static func reasons() {
        let pending = row("first")
        func reason(_ activity: String?, blocked: Blocked? = nil, ahead: Int = 0, message: QueuedMessage? = nil, current: Bool = true) -> String {
            (message ?? pending).waitReason(unit: Unit(name: "worker", activity: activity, blocked: blocked), ahead: ahead, current: current)
        }
        precondition(reason("working") == "Agent busy · waits for this turn to finish" && reason("running") == "Agent busy · waits for this turn to finish")
        precondition(reason("needs_you") == "Waits for you to answer the agent" && reason("working", blocked: Blocked(kind: "dialog")) == "Waits for you to answer the agent")
        precondition(reason("idle", blocked: Blocked(kind: "limit")) == "Waits for the usage limit to reset")
        precondition(reason("needs_you", blocked: Blocked(kind: "input_held")) == "Held · submit or clear the text in Terminal" && Blocked(kind: "input_held").terminalOnly)
        precondition(reason("starting") == "Waits for the agent to start" && reason("moving") == "Waits for the move to finish" && reason("stopped") == "Session unavailable · waits for restart")
        precondition(reason("idle") == "Sends at the next ready point" && pending.waitReason(unit: nil, ahead: 0, current: true) == "Session unavailable · showing saved queue")
        precondition(reason("working", ahead: 1) == "Waits for the message ahead of it" && reason("working", ahead: 3) == "Waits for 3 messages ahead of it")
        precondition(reason("working", current: false) == "Previous conversation · held without sending" && pending.queueState(current: false) == .kept)
        precondition(reason("working", message: row("first", "delivering")) == "Sending now" && row("first", "delivering").queueState(current: true) == .sending)
        precondition(row("first", "delivery_unknown").queueState(current: false) == .uncertain)
        var failed = pending; failed.error = CLIError(code: "attachment_changed")
        precondition(failed.queueState(current: true) == .attention && reason("idle", message: failed) == "Check the attachment")
        failed.error = CLIError(code: "busy")
        precondition(reason("idle", message: failed) == "Waits for you to check it")
        failed.error = CLIError(code: "busy", message: "Input belongs to the previous conversation; it will not be sent")
        precondition(failed.queueState(current: true) == .attention && failed.queueState(current: false) == .kept, "A replaced conversation's row is kept, not flagged, even though the engine stamps it with an error")
        precondition(reason("working", message: failed, current: false) == "Previous conversation · held without sending" && failed.error?.sentence("Fallback") == "Input belongs to the previous conversation; it will not be sent")
        var stranded = row("first", "delivering"); stranded.error = failed.error
        precondition(stranded.queueState(current: false) == .kept && reason("idle", message: stranded, current: false) == "From the previous conversation")
        var unknown = row("first", "delivery_unknown"); unknown.error = failed.error
        precondition(unknown.queueState(current: false) == .uncertain && reason("idle", message: unknown, current: false).contains("Delivery is unconfirmed"))
        var placed = row("first", "delivered"); placed.draft = true
        precondition(placed.queueState(current: true) == .placed && pending.queueState(current: true) == .queued)
    }

    static func uncertainPaste() {
        var message = row("long", "delivery_unknown")
        message.text += String(repeating: "garden request\n", count: 2048)
        let warning = message.waitReason(unit: nil, ahead: 0, current: true, available: false)
        precondition(warning.contains("Delivery is unconfirmed") && warning.contains("won’t retry"))
        precondition(warning.contains("Pasted text may still be in Terminal") && warning.contains("Check Terminal before sending again"))
        precondition(QueuedMessage.dismissHelp.contains("stops delivery checks") && QueuedMessage.dismissHelp.contains("leaves Terminal text untouched"))
        precondition(warning.contains(QueuedMessage.dismissHelp) && warning.count < 256 && !warning.contains("Synthetic"))
        message.error = CLIError(code: "operation_outcome_unknown", details: .object(["reason": .string("paste_requested")]))
        precondition(message.waitReason(unit: nil, ahead: 0, current: false) == warning)
        let dismiss = QueueChange(action: "cancel", selector: "unit", message: message, revision: 3)
        precondition(dismiss.arguments == ["queue", "cancel", "unit", "long", "--revision", "3"])
    }

    static func projection() {
        func summary(_ rows: [QueuedMessage], inline: QueuedMessage? = nil) -> QueueSummary {
            QueueSummary(visible: rows, inline: inline) { $0.conversation_revision == 2 }
        }
        let pending = row("wait", revision: 2)
        let held = (1...19).map { row("old-\($0)", revision: 1) }
        let twenty = summary(held + [pending])
        precondition(twenty.label == "1 waiting · 19 held" && twenty.ahead(of: pending) == 0)
        let uncertain = row("unknown", "delivery_unknown", revision: 1)
        var attention = row("check", revision: 2)
        attention.error = CLIError(code: "attachment_changed")
        let blocked = summary([attention, pending])
        precondition(blocked.label == "1 waiting · 1 for review")
        precondition(blocked.ahead(of: pending) == 1)
        precondition(pending.waitReason(unit: Unit(activity: "idle"), ahead: blocked.ahead(of: pending), current: true) == "Waits for the message ahead of it")
        var placed = row("placed", "delivered", revision: 2)
        placed.draft = true
        let sending = row("send", "delivering", revision: 2)
        let next = row("next", revision: 2)
        let mix = summary([held[0], uncertain, placed, attention, sending, pending, next])
        precondition(mix.label == "2 waiting · 1 sending · 1 held · 1 uncertain · 1 for review · 1 placed in Terminal")
        precondition(mix.ahead(of: pending) == 2 && mix.ahead(of: next) == 3)
        precondition(summary([placed], inline: pending).label == "1 waiting · 1 placed in Terminal")
        precondition(summary([], inline: sending).label == "0 waiting · 1 sending")
        precondition(summary([uncertain, attention]).label == "0 waiting · 1 uncertain · 1 for review")
        var draft = row("draft", revision: 2)
        draft.draft = true
        precondition(summary([draft]).label == "0 waiting · 1 awaiting placement")
        draft.status = "delivering"
        precondition(summary([draft]).label == "0 waiting · 1 placing")
        precondition(summary([row("future", "future", revision: 2)]).label == "0 waiting · 1 unknown")

        var released = pending
        released.error = CLIError(kind: "not_ready", code: "busy", details: .object([
            "attempt_id": .string("attempt"), "input_outcome": .string("not_attempted")
        ]))
        precondition(summary([released]).label == "1 waiting")
        precondition(released.waitReason(unit: Unit(activity: "idle"), ahead: 0, current: true).contains("no input attempted"))
        precondition(released.waitReason(unit: Unit(activity: "working"), ahead: 0, current: true, available: false) == "Session unavailable · showing saved queue")
        precondition(pending.waitReason(unit: Unit(activity: "unknown"), ahead: 0, current: true) == "Session readiness unknown")
        released.error?.details = nil
        precondition(summary([released]).label == "0 waiting · 1 for review")
    }

    @MainActor static func sessions() async throws {
        let suite = "queue-sessions-" + UUID().uuidString
        let prefs = UserDefaults(suiteName: suite)!
        defer { prefs.removePersistentDomain(forName: suite) }
        let runner = QueueRunner()
        let store = AirshipStore(env: ["AIRSHIP_MOCK": "1"], runner: runner, preferences: prefs)
        let chat = store.chat
        let message = row("first", revision: 2)
        func reply(_ revision: Int, _ rows: [QueuedMessage]) throws -> Envelope {
            .success(try JSONDecoder().decode(JSONValue.self, from: JSONEncoder().encode(MessageQueue(revision: revision, messages: rows))))
        }
        func show(_ activity: String) {
            let worker = Unit(name: "worker", activity: activity, queue: MessageQueue(revision: 3, messages: [message]), unit_id: "u-worker", conversation_revision: 2)
            let other = Unit(name: "other", activity: "idle", unit_id: "u-other", conversation_revision: 7)
            store.frames["box-a"] = HostStatus(id: "box-a", reachable: true, units: [worker, other])
        }
        func open() {
            chat.cancelQueueEdit()
            chat.beginQueueEdit(message, revision: 3)
            chat.queueEditText = "Mine"
        }
        func holds(_ text: String, _ revision: Int) -> Bool {
            chat.editingMessage?.id == message.id && chat.editingMessage?.text == text && chat.queueEditText == "Mine" && chat.queueEditRevision == revision
        }
        func edit(_ target: TermTarget) async { open(); await save(target) }
        func save(_ target: TermTarget) async {
            chat.changeQueue("edit", message: chat.editingMessage, revision: chat.queueEditRevision, target: target, store: store)
            await waitForQueue()
        }
        func waitForQueue() async {
            let deadline = Date().addingTimeInterval(5)
            while chat.queueBusy, Date() < deadline { await Task.yield() }
            precondition(!chat.queueBusy)
        }
        let stale = Envelope.local("queue_changed", "The queue changed before this action applied")
        show("idle")
        store.openTerminal("box-a", "worker")
        let target = store.terminal!
        precondition(ChatQueue.canEdit(target, store: store))

        let second = row("second", revision: 2)
        open()
        chat.beginQueueEdit(second, revision: 4)
        precondition(holds(message.text, 3), "Choosing another row preserves the open edit and its original base")
        chat.cancelQueueEdit()
        chat.beginQueueEdit(second, revision: 4)
        precondition(chat.editingMessage?.id == second.id && chat.queueEditText == second.text, "Cancelling lets another row open")
        open()
        chat.beginQueueEdit(second, revision: 4)
        var theirs = message; theirs.text = "Theirs"
        runner.replies = [stale, try reply(4, [theirs, second])]
        await save(target)
        precondition(runner.calls == [
            ["queue", "edit", "u-worker", message.id, "--revision", "3", "--text", "Mine"],
            ["queue", "ls", "u-worker"]
        ] && chat.queueFailure != nil)
        precondition(holds("Theirs", 4), "A conflict keeps the user's text and shows the other edit")

        let invalid = Envelope.local("invalid_value", "Queued text cannot be a session command")
        runner.calls = []; runner.replies = [invalid, try reply(4, [theirs])]
        await edit(target)
        precondition(chat.queueFailure?.code == "invalid_value" && holds(message.text, 3), "Another failure never adopts an edit the user was not told about")
        runner.replies = [stale, try reply(4, [theirs])]
        await save(target)
        precondition(runner.calls.map { $0[1] } == ["edit", "ls", "edit", "ls"] && chat.queueFailure?.code == "queue_changed" && holds("Theirs", 4), "The next save reports the conflict")
        runner.replies = [try reply(5, [theirs, second])]
        await save(target)
        precondition(runner.calls.last?.contains("4") == true && chat.editingMessage == nil && chat.queueFailure == nil, "Saving again after the notice replaces the other edit")
        chat.beginQueueEdit(second, revision: 5)
        precondition(chat.editingMessage?.id == second.id, "Saving lets another row open")
        runner.replies = [invalid, try reply(5, [message])]
        await edit(target)
        precondition(holds(message.text, 5), "An unchanged row advances the edit's base")

        func leaving(_ rows: [QueuedMessage]) async throws {
            store.openTerminal("box-a", "worker")
            chat.selectDraft(target, store: store)
            chat.cancelQueueEdit(); runner.calls = []; store.toast = nil
            runner.replies = [stale, try reply(5, rows), try reply(6, rows)]
            runner.onList = {
                store.openTerminal("box-a", "other")
                chat.selectDraft(store.terminal!, store: store)
            }
            await edit(target)
            runner.onList = {}
            precondition(chat.queueFailure == nil && chat.editingMessage == nil, "Another session never shows this session's failure or edit")
            store.openTerminal("box-a", "worker")
            chat.selectDraft(target, store: store)
        }
        try await leaving([message])
        precondition(runner.calls.map { $0[1] } == ["edit", "ls", "edit"] && store.toast == nil && chat.editingMessage == nil, "Switching sessions does not refuse the retry and a saved edit stays closed")
        try await leaving([theirs])
        precondition(runner.calls.map { $0[1] } == ["edit", "ls"] && store.toast?.error == true && holds(message.text, 3), "An edit refused after switching sessions is reported and kept with its original base")
        runner.replies = [stale, try reply(6, [theirs])]
        runner.onList = {
            store.openTerminal("box-a", "other"); chat.selectDraft(store.terminal!, store: store)
            store.openTerminal("box-a", "worker"); chat.selectDraft(target, store: store)
        }
        await edit(target)
        runner.onList = {}
        precondition(chat.queueFailure?.code == "queue_changed" && holds("Theirs", 6), "Returning before a save is refused shows the conflict beside the open editor")
        runner.replies = [try reply(7, [message])]
        chat.changeQueue("reorder", order: [message.id], originalOrder: [message.id], target: target, store: store)
        await waitForQueue()
        precondition(holds("Theirs", 6), "Moving a row keeps an open edit")

        let third = row("third", revision: 2)
        let original = [message, second, third], movedElsewhere = [message, third, second]
        chat.observeQueue(MessageQueue(revision: 7, messages: original), target: target)
        runner.calls = []; runner.replies = [stale, try reply(8, movedElsewhere)]
        chat.changeQueue("reorder", order: [second.id, message.id, third.id], originalOrder: original.map(\.id), revision: 7, target: target, store: store)
        await waitForQueue()
        precondition(runner.calls == [
            ["queue", "reorder", "u-worker", second.id, message.id, third.id, "--revision", "7"],
            ["queue", "ls", "u-worker"]
        ], "Concurrent reorders refresh the queue without sending a second mutation")
        precondition(chat.queue(nil).messages?.map(\.id) == movedElsewhere.map(\.id) && chat.queueFailure?.code == "queue_changed")

        show("stopped")
        store.openTerminal("box-a", "worker")
        chat.selectDraft(target, store: store)
        precondition(!ChatQueue.canEdit(target, store: store) && !chat.queueProjection(store.unitForDisplay(target)).messages.isEmpty)
        runner.calls = []; runner.replies = [try reply(9, [message])]
        await edit(target)
        precondition(runner.calls.isEmpty, "A finished session's queue is read-only")
        await ChatQueue.refresh(target, chat: chat, store: store)
        precondition(runner.calls == [["queue", "ls", "u-worker"]] && chat.queue(nil).revision == 9 && chat.queueFailure == nil)
    }

    @MainActor static func projectionUpdates() {
        let store = AirshipStore(env: ["AIRSHIP_MOCK": "1"], runner: QueueRunner())
        let chat = store.chat
        var sent = row("tracked", revision: 2)
        sent.operation = "tracked-op"
        var other = row("other", revision: 2)
        other.operation = "other-op"
        let waiting = MessageQueue(revision: 3, messages: [sent, other])
        let unit = Unit(name: "worker", activity: "working", queue: waiting, unit_id: "u-worker", conversation_revision: 2)
        store.frames["box-a"] = HostStatus(id: "box-a", reachable: true, units: [unit])
        store.openTerminal("box-a", "worker")
        let target = store.terminal!
        defer { store.shutdown() }
        let input = ConversationInput(text: sent.text, command: ["send", "u-worker"], operationID: sent.operation,
                                      unitID: "u-worker", conversationRevision: 2, phase: .queued)
        chat.inputs = [input]
        let before = chat.queueProjection(unit)
        precondition(before.inputs.isEmpty && before.messages.map(\.id) == [sent.id, other.id])
        for _ in 0..<120 {
            chat.draft += "x"
            precondition(chat.queueProjection(unit) === before, "Typing keeps the shared queue projection")
        }
        chat.beginQueueEdit(other, revision: waiting.revision)
        let editing = chat.queueProjection(unit)
        chat.queueEditText = "Uncommitted"
        precondition(editing !== before && chat.queueProjection(unit) === editing)

        sent.status = "delivered"
        sent.native_event_id = "tracked-native-event"
        chat.observeQueue(MessageQueue(revision: waiting.revision, messages: [sent, other]), target: target)
        let delivered = chat.queueProjection(unit)
        precondition(delivered.messages.map(\.id) == [other.id] && delivered.inputs.map(\.id) == [input.id])
        precondition(delivered.inputs.first?.phase == .delivered && chat.queueEditText == "Uncommitted")

        other.text = "Changed on host"
        chat.observeQueue(MessageQueue(revision: waiting.revision, messages: [sent, other]), target: target)
        precondition(chat.queueProjection(unit).messages.first?.text == other.text, "A same-revision snapshot can update a visible row")
        print("Queue projection reused for 120 composer edits")
    }

    @MainActor static func inspections() async {
        let suite = "queue-inspection-" + UUID().uuidString
        let prefs = UserDefaults(suiteName: suite)!
        defer { prefs.removePersistentDomain(forName: suite) }
        let runner = QueueRunner()
        let store = AirshipStore(env: ["AIRSHIP_MOCK": "1"], runner: runner, preferences: prefs)
        store.openTerminal("box-a", "worker")
        let target = store.terminal!, chat = store.chat
        let failure = Envelope.local("operation_outcome_unknown", "Unknown delivery")
        let earlier = ConversationInput(text: "Earlier send", command: [], operationID: "op-earlier", phase: .unknown, failure: failure)
        let queueOnly = ConversationInput(text: "Queue-only send", command: [], unitID: "u-worker", phase: .unknown, failure: failure)
        var latestFailure = failure
        latestFailure.error?.details = .object(["operation_id": .string("op-latest")])
        let latest = ConversationInput(text: "Latest failed send", command: [], phase: .unknown, failure: latestFailure)
        chat.inputs = [earlier, queueOnly, latest, ConversationInput(text: "Still sending", command: [], operationID: "op-submitting")]
        chat.sendFailure = latestFailure

        guard let dockInput = chat.inputToInspect, dockInput.id == latest.id else {
            preconditionFailure("The send failure notice skips a submission still in progress")
        }
        let selections = [
            (earlier, ["operation", "show", "op-earlier"]),
            (queueOnly, ["queue", "ls", "u-worker"]),
            (dockInput, ["operation", "show", "op-latest"])
        ]
        for (input, expected) in selections {
            let copied = chat.inspectionArguments(for: input, target: target, store: store)
            precondition(copied == expected, "Copy targets the selected failed send")
            runner.calls = []
            if expected[0] == "operation" {
                runner.replies = [.success(.object(["operation": .object(["id": .string(expected[2]), "phase": .string("failed")])]))]
            } else {
                runner.replies = [.success(.object(["revision": .number(1), "messages": .array([])]))]
            }
            await chat.inspectInput(input, target: target, store: store)
            precondition(runner.calls == [copied], "Check delivery and Copy use the same lookup for the failed send")
        }
    }

    static func main() async throws {
        uncertainPaste()
        retries()
        sentences()
        reasons()
        projection()
        await projectionUpdates()
        try await sessions()
        await inspections()
        print("PASS queue")
    }
}
