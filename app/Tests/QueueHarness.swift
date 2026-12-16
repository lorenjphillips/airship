import Foundation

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
        guard case .refused = edit.retry(after: stale, on: MessageQueue(revision: 5, messages: [first]), editable: { _ in false }) else { preconditionFailure("Edit respects the conversation gate") }

        let reorder = QueueChange(action: "reorder", selector: "unit", order: ["second", "first"], revision: 3)
        precondition(reorder.arguments == ["queue", "reorder", "unit", "second", "first", "--revision", "3"])
        guard case .again(let moved) = reorder.retry(after: stale, on: MessageQueue(revision: 6, messages: [row("sent", "delivered"), first, second])) else { preconditionFailure("Reorder retries while the same messages are pending") }
        precondition(moved.revision == 6 && moved.order == ["second", "first"])
        for messages in [[first], [first, second, row("third")], [first, row("third")], [first, row("second", "delivering")]] {
            guard case .refused(let refusal) = reorder.retry(after: stale, on: MessageQueue(revision: 6, messages: messages)) else { preconditionFailure("Reorder does not retry a different set of messages") }
            precondition(refusal.code == "queue_changed" && refusal.error?.hint != nil)
        }
        precondition(QueueChange(action: "remove", selector: "unit", revision: 1).retry(after: stale, on: MessageQueue(revision: 2)) == .refused(stale), "Unknown actions are never repeated")
    }

    static func sentences() {
        precondition(Envelope.local("queue_changed", "DeliveryCode(\"queue_changed\")").sentence("Could not change the queue") == "The queue changed before this action applied.")
        precondition(Envelope.local("unlisted", "DeliveryCode(\"unlisted\")").sentence("Could not change the queue") == "Could not change the queue")
        precondition(Envelope.local("internal", "RevisionChanged").sentence("Message was not sent") == "Message was not sent")
        precondition(Envelope.local("busy", "storage::Error::StoreBusy").sentence("Message was not sent") == "The agent is busy. Try again in a moment.")
        precondition(Envelope.local("busy", "The agent is finishing a turn (about 10 s)").sentence("Message was not sent") == "The agent is finishing a turn (about 10 s)")
        precondition(Envelope.local("queue_changed", "  ").sentence("Fallback") == "The queue changed before this action applied.")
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

    static func uncertainPaste() throws {
        let payload = #"{"id":"long","status":"delivery_unknown","text":"[synthetic] ","error":{"code":"operation_outcome_unknown","details":{"input_stage":"paste_requested","submit_intended":false}}}"#
        var message = try JSONDecoder().decode(QueuedMessage.self, from: Data(payload.utf8))
        message.text += String(repeating: "garden request\n", count: 2048)
        func explanation() -> String {
            message.waitReason(unit: nil, ahead: 0, current: true, available: false)
        }
        let paste = explanation()
        precondition(paste.contains("requested a paste") && paste.contains("didn’t request submission"))
        precondition(paste.contains("won’t retry") && paste.contains("Pasted text may still be in Terminal"))
        precondition(paste.contains("Check Terminal before sending again") && paste.contains("only removes the queue entry"))
        precondition(paste.count < 256 && !paste.contains("synthetic"))
        let dismiss = QueueChange(action: "cancel", selector: "unit", message: message, revision: 3)
        precondition(dismiss.arguments == ["queue", "cancel", "unit", "long", "--revision", "3"])

        message.error = nil
        let legacy = explanation()
        precondition(legacy.contains("Delivery is unconfirmed") && legacy.contains("Check Terminal before sending again"))
        precondition(legacy.contains("won’t retry") && legacy.contains("only removes the queue entry"))
        message.error = CLIError(code: "operation_outcome_unknown", message: paste)
        for details: JSONValue in [
            .object(["reason": .string("paste_requested")]),
            .object(["input_stage": .string("paste_requested")]),
            .object(["input_stage": .string("paste_requested"), "submit_intended": .bool(true)]),
            .object(["input_stage": .string("future"), "submit_intended": .bool(false)])
        ] {
            message.error?.details = details
            precondition(explanation() == legacy)
        }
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

    static func main() throws {
        try uncertainPaste()
        retries()
        sentences()
        reasons()
        projection()
        print("PASS queue")
    }
}
