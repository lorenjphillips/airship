import Foundation

struct Activity { init?(rawValue: String) { return nil }; var title: String { "" } }

@main struct DraftHarness {
    @MainActor static func pruning() throws {
        let name = "airship-draft-prune-" + UUID().uuidString
        let defaults = UserDefaults(suiteName: name)!
        defer { defaults.removePersistentDomain(forName: name) }
        let now = Date(), day = 86_400.0
        func age(_ days: Double) -> Double { now.timeIntervalSince1970 - days * day }
        let records: [(String, ConversationDrafts.Draft, Double?)] = [
            ("studio|unit:recent", .init(deliveredIDs: ["sent"], title: "recent"), age(2)),
            ("studio|unit:closed", .init(deliveredIDs: ["sent"], title: "closed"), age(45)),
            ("studio|unit:unsent", .init(text: "Unsent words", title: "unsent"), age(45)),
            ("studio|unit:ancient", .init(text: "Very old words", title: "ancient"), age(200)),
            ("studio|unit:unstamped", .init(title: "unstamped"), nil),
        ]
        for (key, draft, _) in records { defaults.set(try JSONEncoder().encode(draft), forKey: DraftWriter.storageKey(key)) }
        defaults.set(records.map(\.0), forKey: DraftWriter.indexKey)
        defaults.set(Dictionary(uniqueKeysWithValues: records.compactMap { key, _, seen in seen.map { (key, $0) } }), forKey: DraftWriter.seenKey)
        let drafts = ConversationDrafts(defaults: defaults)
        drafts.configure(durable: true)
        let kept = Set(defaults.stringArray(forKey: DraftWriter.indexKey) ?? [])
        precondition(kept == ["studio|unit:recent", "studio|unit:unsent", "studio|unit:unstamped"], "Empty records for long-absent conversations and very old drafts are pruned")
        precondition(defaults.data(forKey: DraftWriter.storageKey("studio|unit:closed")) == nil && defaults.data(forKey: DraftWriter.storageKey("studio|unit:ancient")) == nil, "Pruned records leave no data behind")
        precondition(drafts.get("studio|unit:unsent").text == "Unsent words" && drafts.get("studio|unit:closed").deliveredIDs == nil)
        let stamps = defaults.dictionary(forKey: DraftWriter.seenKey) as? [String: Double] ?? [:]
        precondition(Set(stamps.keys) == kept && (stamps["studio|unit:unstamped"] ?? 0) >= now.timeIntervalSince1970 - 5, "Records without a stamp start aging now")
        drafts.flush()
        let touched = defaults.dictionary(forKey: DraftWriter.seenKey) as? [String: Double] ?? [:]
        precondition((touched["studio|unit:unsent"] ?? 0) >= now.timeIntervalSince1970 - 5 && touched["studio|unit:recent"] == stamps["studio|unit:recent"], "Opening a conversation renews its record and leaves the others alone")
        _ = drafts.recoverable(excluding: nil); drafts.flush()
        precondition((defaults.dictionary(forKey: DraftWriter.seenKey) as? [String: Double])?["studio|unit:recent"] == stamps["studio|unit:recent"], "Listing saved drafts does not renew them")
        for index in 0..<(ConversationDrafts.cap + 20) { drafts.put(.init(deliveredIDs: ["sent"], title: "bulk"), key: "studio|unit:bulk-\(index)") }
        drafts.flush()
        let reopened = ConversationDrafts(defaults: defaults)
        reopened.configure(durable: true)
        let bounded = Set(defaults.stringArray(forKey: DraftWriter.indexKey) ?? [])
        precondition(bounded.count == ConversationDrafts.cap && bounded.contains("studio|unit:unsent"), "The record count is bounded and unsent text outlives empty records")
        precondition(reopened.get("studio|unit:unsent").text == "Unsent words")
        print("Draft records are pruned by age and count.")
    }

    @MainActor static func main() throws {
        try reservations()
        try pruning()
        try controlReceipts()
        let name = "airship-draft-tests-" + UUID().uuidString
        let defaults = UserDefaults(suiteName: name)!
        defer { defaults.removePersistentDomain(forName: name) }
        let first = ConversationDrafts(defaults: defaults)
        first.configure(durable: true)
        let failure = Envelope.local("busy", "Still working", hint: "Retry the send")
        let a = ConversationDrafts.Draft(text: "/review docs/", session: "session-a", slashSelection: 3,
                                         slashDismissed: "/review docs/", failure: failure, command: ["send", "worker", "--text", "/review docs/"], deliveredIDs: ["delivered-message"])
        first.put(a, key: "studio|worker")
        first.put(.init(text: "Other host", session: "session-b"), key: "box-a|worker")
        first.put(.init(text: "Other unit"), key: "studio|other")
        let relaunched = ConversationDrafts(defaults: defaults)
        relaunched.configure(durable: true)
        precondition(relaunched.get("studio|worker").text == a.text)
        precondition(relaunched.get("studio|worker").slashSelection == 3)
        precondition(relaunched.get("studio|worker").slashDismissed == a.slashDismissed)
        precondition(relaunched.get("studio|worker").failure == failure)
        precondition(relaunched.get("studio|worker").command == a.command)
        precondition(relaunched.get("studio|worker").deliveredIDs == ["delivered-message"])
        var refreshed = relaunched.get("studio|worker"); refreshed.session = "new-session"
        relaunched.put(refreshed, key: "studio|worker")
        precondition(relaunched.get("studio|worker").text == a.text)
        relaunched.put(.init(), key: "studio|worker")
        precondition(relaunched.get("box-a|worker").text == "Other host")
        precondition(relaunched.get("studio|other").text == "Other unit")
        let mock = ConversationDrafts(defaults: defaults)
        mock.configure(durable: false)
        precondition(mock.get("box-a|worker").text.isEmpty)
        mock.put(.init(text: "Synthetic"), key: "box-a|worker")
        let returning = ConversationDrafts(defaults: defaults); returning.configure(durable: true)
        precondition(returning.get("box-a|worker").text == "Other host")
        let missing = try JSONDecoder().decode(MessageQueue.self, from: Data(#"{"messages":[{"id":"x","extra":true},{"text":44}]}"#.utf8))
        precondition(missing.messages?.first?.id == "x")
        precondition(missing.messages?.last?.id == "")
        let delivered = QueuedMessage(id: "first", text: "Same prompt", status: "delivered", created: 1, delivered_at: 3, session_id: "session", native_event_id: "event-1")
        let repeated = QueuedMessage(id: "second", text: "Same prompt", status: "delivered", created: 4, delivered_at: 6, session_id: "session", native_event_id: "event-2")
        let pending = QueuedMessage(id: "pending", text: "Same prompt", status: "pending", created: 1)
        let queue = MessageQueue(revision: 3, messages: [delivered, repeated, pending])
        let seen = queue.acknowledgedIDs(known: [], nativeEventIDs: ["event-1"], session: "session")
        precondition(seen == ["first"])
        precondition(queue.acknowledgedIDs(known: seen, nativeEventIDs: [], session: "session") == seen)
        precondition(queue.acknowledgedIDs(known: seen, nativeEventIDs: ["event-2"], session: "session") == ["first", "second"])
        precondition(queue.acknowledgedIDs(known: [], nativeEventIDs: ["unrelated"], session: "session").isEmpty)
        precondition(MessageQueue().acknowledgedIDs(known: seen, nativeEventIDs: [], session: "session") == seen)
        precondition(MessageQueue(messages: [pending]).acknowledgedIDs(known: seen, nativeEventIDs: [], session: "session").isEmpty)
        precondition(queue.acknowledgedIDs(known: [], nativeEventIDs: ["event-1", "event-2"], session: "different").isEmpty)
        let file = DraftAttachment(path: "/example/notes.md", name: "notes.md", size: 24, kind: "file", thumbnail: Data([1, 2]), lineStart: 2, lineEnd: 4)
        let files = ConversationDrafts.Draft(text: "Read", attachments: [file], attachmentFailure: failure, attachmentCommand: ["send", "worker", "--attach", file.path])
        relaunched.put(files, key: "studio|worker")
        let filesRelaunched = ConversationDrafts(defaults: defaults); filesRelaunched.configure(durable: true)
        precondition(filesRelaunched.get("studio|worker").attachments == [file])
        precondition(filesRelaunched.get("studio|worker").attachmentFailure == failure)
        precondition(filesRelaunched.get("studio|worker").attachmentCommand == files.attachmentCommand)
        precondition(file.arguments == ["--attach-range", "/example/notes.md:2:4"])
        precondition(DraftAttachment(path: "/example/a b.png", name: "a b.png", size: 1, kind: "image").arguments == ["--attach", "/example/a b.png"])
        let descriptors = try JSONDecoder().decode(MessageQueue.self, from: Data(#"{"messages":[{"id":"files","attachments":[{"name":"notes.md","host_path":"/host/notes.md","size":24,"kind":"file","extra":true}]}]}"#.utf8))
        precondition(descriptors.messages?.first?.attachments?.first?.name == "notes.md")
        let sparse = try JSONDecoder().decode(ChatAttachment.self, from: Data("{}".utf8))
        precondition(sparse.name == nil && sparse.size == nil)
        var intent = ConversationInput(text: "Exact message", command: ["send", "worker"], messageID: "message")
        intent.complete(.success(.object(["result": .string("sent")])))
        intent.complete(.success(.object(["result": .string("queued")])))
        precondition(intent.phase == .delivered, "Late queued success cannot regress confirmed delivery")
        intent.phase = .unknown
        intent.observe(QueuedMessage(id: "message", text: "Exact message", status: "pending"))
        precondition(intent.phase == .unknown && intent.fenced, "Pending observation cannot erase unknown input")
        intent.observe(QueuedMessage(id: "message", text: "Exact message", status: "delivering"))
        precondition(intent.phase == .unknown, "Attempt observation cannot clear uncertainty")
        intent.observe(QueuedMessage(id: "message", text: "Exact message", status: "delivered", session_id: "native"))
        precondition(intent.phase == .delivered && !intent.fenced, "Exact message receipt resolves uncertainty")
        intent.phase = .unknown; intent.attemptObserved = true; intent.queueRevision = 8
        relaunched.put(.init(inputs: [intent]), key: "studio|worker")
        let receiptStore = ConversationDrafts(defaults: defaults); receiptStore.configure(durable: true)
        var restored = receiptStore.get("studio|worker").inputs![0]
        restored.observe(QueuedMessage(id: "message", status: "pending"), revision: 7, authoritative: true)
        precondition(restored.phase == .unknown && restored.queueRevision == 8, "Persisted attempt and queue revision reject older inspection snapshots")
        restored.unitID = "original-unit"; restored.launchID = "original-launch"; restored.conversationRevision = 7
        let originalBinding = restored.binding
        restored.observe(QueuedMessage(id: "message", status: "delivered", conversation_revision: 8), revision: 9, authoritative: true)
        precondition(restored.phase == .unknown && restored.binding == originalBinding, "Different-generation queue evidence cannot settle an old unknown input")
        relaunched.put(.init(inputs: [restored], binding: ConversationBinding(unitID: "original-unit", launchID: "original-launch", revision: 8)), key: "studio|worker")
        let generationStore = ConversationDrafts(defaults: defaults); generationStore.configure(durable: true)
        precondition(generationStore.get("studio|worker").binding?.revision == 8 && generationStore.get("studio|worker").inputs?.first?.binding == originalBinding, "Current draft and original input bindings persist independently")
        let legacyUnit = try JSONDecoder().decode(Unit.self, from: Data(#"{"name":"legacy","extra":true}"#.utf8))
        precondition(legacyUnit.conversationBinding.sendArguments.isEmpty && legacyUnit.conversation_revision == nil)
        let currentUnit = try JSONDecoder().decode(Unit.self, from: Data(#"{"unit_id":"unit","launch_id":"launch","conversation_revision":0}"#.utf8))
        precondition(currentUnit.conversationBinding.sendArguments == ["--launch-id", "launch", "--conversation-revision", "0"])
        for text in ["", "Exact unsent text\n\t  "] {
            generationStore.put(.init(text: text, attachments: [file], attachmentFailure: failure, attachmentCommand: ["send", "original"]), key: "box-a|unit:original")
            generationStore.put(.init(), key: "box-b|unit:current")
            let entry = generationStore.recoverable(excluding: nil).first { $0.id == "box-a|unit:original" }!
            precondition(!generationStore.recover(entry, into: "box-b|unit:current"), "Cross-host attachment recovery refuses path retargeting")
            precondition(generationStore.get(entry.id).text == text && generationStore.get(entry.id).attachments == [file] && generationStore.get(entry.id).attachmentFailure == failure, "Cross-host refusal retains the complete origin draft")
            precondition(generationStore.get("box-b|unit:current").text.isEmpty && (generationStore.get("box-b|unit:current").attachments ?? []).isEmpty, "Cross-host refusal leaves destination untouched")
        }
        generationStore.put(.init(text: "Text only\n\t  "), key: "box-a|unit:text")
        let textRecovery = generationStore.recoverable(excluding: nil).first { $0.id == "box-a|unit:text" }!
        precondition(generationStore.recover(textRecovery, into: "box-b|unit:current") && generationStore.get("box-b|unit:current").text == textRecovery.draft.text, "Text-only recovery preserves exact text across hosts")
        generationStore.put(.init(text: "Original saved text", attachments: [file]), key: "box-a|unit:original")
        generationStore.put(.init(), key: "box-a|unit:current")
        let recovery = generationStore.recoverable(excluding: nil).first { $0.id == "box-a|unit:original" }!
        generationStore.put(.init(text: "Newer saved text", attachments: [file], attachmentFailure: failure, attachmentCommand: ["send", "source-unit"]), key: recovery.id)
        precondition(!generationStore.recover(recovery, into: "box-a|unit:current") && generationStore.get(recovery.id).text == "Newer saved text", "A stale recovery sheet never consumes changed source text")
        let currentRecovery = generationStore.recoverable(excluding: nil).first { $0.id == recovery.id }!
        precondition(generationStore.recover(currentRecovery, into: "box-a|unit:current"))
        precondition(generationStore.get("box-a|unit:current").text == "Newer saved text" && generationStore.get("box-a|unit:current").attachments == [file], "Same-host recovery preserves the exact draft")
        precondition(generationStore.get("box-a|unit:current").attachmentFailure == nil && generationStore.get("box-a|unit:current").attachmentCommand == [], "Recovery never transfers a source-targeted failure command")
        print("Draft, attachment, delivery acknowledgement, paging and tolerance checks passed")
    }
    static func controlReceipts() throws {
        var checks = 0
        func check(_ value: Bool) { precondition(value, "Control receipt ownership"); checks += 1 }
        let raw = #"{"id":"control","text":"/clear","status":"delivered","operation":"operation","session_id":"original","conversation_revision":0,"control_receipt":{"kind":"clear","session_id":"next","conversation_revision":1,"future":true}}"#
        let row = try JSONDecoder().decode(QueuedMessage.self, from: Data(raw.utf8))
        let original = ConversationInput(text: "/clear", command: ["send", "unit", "--queue"], session: "original", messageID: "control", operationID: "operation", unitID: "unit", launchID: "launch", conversationRevision: 0, phase: .unknown)
        var input = original
        input.observe(row, revision: 1)
        check(!input.fenced && input.isControlled && input.transcriptEvent == nil && input.nativeEventID == nil)
        check(input.session == "original" && input.conversationRevision == 0 && input.text == original.text && input.id == original.id)
        let queue = MessageQueue(revision: 1, messages: [row])
        check(queue.acknowledgedIDs(known: [], nativeEventIDs: [], session: "original", conversationRevision: 0) == ["control"])
        check(queue.acknowledgedIDs(known: [], nativeEventIDs: [], session: "next", conversationRevision: 1) == ["control"])
        check(queue.acknowledgedIDs(known: [], nativeEventIDs: [], session: "unrelated", conversationRevision: 1).isEmpty)
        check(queue.acknowledgedIDs(known: [], nativeEventIDs: [], session: "original", conversationRevision: 1).isEmpty)
        check(queue.acknowledgedIDs(known: [], nativeEventIDs: [], session: "next", conversationRevision: 0).isEmpty)
        check(queue.acknowledgedIDs(known: [], nativeEventIDs: [], session: "original").isEmpty)
        input = try JSONDecoder().decode(ConversationInput.self, from: JSONEncoder().encode(input))
        check(input.isControlled && input.transcriptEvent == nil)
        let encoded = try JSONEncoder().encode(input)
        let stored = try JSONSerialization.jsonObject(with: encoded) as! [String: Any]
        check(stored["phase"] as? String == "delivered" && stored["controlReceipt"] != nil)
        for field in ["message", "operation", "revision"] {
            var legacy = original
            switch field {
            case "message": legacy.messageID = nil
            case "operation": legacy.operationID = nil
            default: legacy.conversationRevision = nil
            }
            legacy.observe(row, revision: 2)
            check(legacy.isControlled && legacy.messageID == "control" && legacy.operationID == "operation" && legacy.conversationRevision == 0)
        }
        var unowned = original; unowned.unitID = nil; unowned.conversationRevision = nil
        unowned.observe(row, revision: 2)
        check(unowned.phase == .unknown && unowned.conversationRevision == nil)
        var overflow = row; overflow.conversation_revision = UInt64.max
        check(overflow.controlReceipt == nil)
        for (before, after) in [(#""kind":"clear""#, #""kind":"unknown""#), (#""session_id":"next""#, #""session_id":"original""#), (#""conversation_revision":1"#, #""conversation_revision":0"#), (#""conversation_revision":1"#, #""conversation_revision":"1""#), (#""operation":"operation""#, #""operation":"""#), (#""status":"delivered""#, #""status":"delivered","draft":true"#), (#""status":"delivered""#, #""status":"delivered","native_event_id":"user""#)] {
            let malformed = try JSONDecoder().decode(QueuedMessage.self, from: Data(raw.replacingOccurrences(of: before, with: after).utf8))
            check(MessageQueue(messages: [malformed]).acknowledgedIDs(known: [], nativeEventIDs: [], session: "original", conversationRevision: 0).isEmpty)
            var unknown = original; unknown.observe(malformed, revision: 2)
            check(unknown.fenced && unknown.transcriptEvent == nil)
        }
        for field in ["message", "operation", "conversation", "session"] {
            var wrong = row
            switch field {
            case "message": wrong.id = "other"
            case "operation": wrong.operation = "other"
            case "conversation": wrong.conversation_revision = 4
            default: wrong.session_id = "unrelated"
            }
            var unknown = original; unknown.observe(wrong, revision: 2)
            check(unknown.fenced && unknown.session == "original")
        }
        var operation = original
        operation.complete(.success(.object(["result": .string("sent"), "control_receipt": .object(["kind": .string("clear"), "session_id": .string("next"), "conversation_revision": .number(1)])])))
        check(operation.isControlled && operation.transcriptEvent == nil && operation.session == "original")
        var wrongOperation = original
        wrongOperation.complete(.success(.object(["result": .string("sent"), "operation_id": .string("other"), "control_receipt": .object(["kind": .string("clear"), "session_id": .string("next"), "conversation_revision": .number(1)])])))
        check(wrongOperation.phase == .unknown && wrongOperation.operationID == "operation")
        var invalidOperation = original
        invalidOperation.complete(.success(.object(["result": .string("sent"), "control_receipt": .object(["kind": .string("clear"), "session_id": .string("original"), "conversation_revision": .number(1)])])))
        check(invalidOperation.phase == .unknown && invalidOperation.transcriptEvent == nil)
        print("Control receipt model: \(checks) checks passed")
    }
    static func reservations() throws {
        var checks = 0
        func check(_ value: Bool) { precondition(value, "Reservation receipt ownership"); checks += 1 }
        var input = ConversationInput(text: "  Exact input\n", command: ["send", "unit", "--queue"], messageID: "message", operationID: "operation", unitID: "unit", launchID: "launch", conversationRevision: 0, phase: .queued)
        var row = QueuedMessage(id: "message", text: input.text, status: "delivering", operation: "operation", conversation_revision: 0)
        for cycle in 0..<4 {
            let revision = cycle * 3 + 1
            row.status = "delivering"
            input.observe(row, revision: revision)
            check(input.fenced)
            var released = row
            released.status = "pending"
            released.error = CLIError(kind: "not_ready", code: "busy", message: "Waiting before input", details: .object(["attempt_id": .string("attempt-\(cycle)"), "input_outcome": .string("not_attempted")]))
            if cycle == 0 {
                var legacy = input; legacy.attemptObserved = true
                legacy = try JSONDecoder().decode(ConversationInput.self, from: JSONEncoder().encode(legacy))
                legacy.observe(released, revision: revision + 1)
                check(legacy.phase == .queued && !legacy.fenced)
            }
            for stale in [revision - 1, revision] {
                var copy = input; copy.observe(released, revision: stale, authoritative: true)
                check(copy.fenced)
            }
            for field in ["message", "operation", "conversation", "proof", "attempt"] {
                var wrong = released
                switch field {
                case "message": wrong.id = "other"
                case "operation": wrong.operation = "other"
                case "conversation": wrong.conversation_revision = 1
                case "proof": wrong.error?.details = .object(["attempt_id": .string("attempt-\(cycle)")])
                default: wrong.error?.details = .object(["attempt_id": .string(""), "input_outcome": .string("not_attempted")])
                }
                var copy = input; copy.observe(wrong, revision: revision + 1, authoritative: true)
                check(copy.fenced)
            }
            var unknown = input
            unknown.observe(QueuedMessage(id: row.id, status: "delivery_unknown", operation: row.operation, conversation_revision: 0), revision: revision + 1)
            unknown.observe(released, revision: revision + 2, authoritative: true)
            check(unknown.phase == .unknown && unknown.fenced)
            if cycle > 0 {
                var staleAttempt = row; staleAttempt.status = "pending"
                var copy = input; copy.observe(staleAttempt, revision: revision + 1)
                check(copy.fenced)
            }
            input.observe(released, revision: revision + 1)
            check(input.phase == .queued && !input.fenced && !input.blocksInput(to: input.binding))
            check(input.messageID == "message" && input.operationID == "operation" && input.text == "  Exact input\n")
            input = try JSONDecoder().decode(ConversationInput.self, from: JSONEncoder().encode(input))
            row = released
        }
        row.status = "delivered"; row.native_event_id = "user"; row.session_id = "native"
        input.observe(row, revision: 20)
        check(input.phase == .delivered && input.nativeEventID == "user")
        print("Reservation model: \(checks) checks passed")
    }
}
