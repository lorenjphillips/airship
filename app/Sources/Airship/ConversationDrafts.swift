import Foundation

struct ConversationInput: Codable, Identifiable, Equatable {
    enum Phase: String, Codable {
        case submitting, accepted, queued, attempted, delivered, unknown, notAttempted, drafted, cancelled
    }
    var id = UUID().uuidString
    var text: String
    var attachments: [DraftAttachment] = []
    var command: [String]
    var created = Date().timeIntervalSince1970
    var session: String?
    var messageID: String?
    var operationID: String?
    var hostCreated: Double?
    var queuedText: String?
    var queuedAttachments: [ChatAttachment]?
    var queueRevision: Int?
    var attemptObserved: Bool?
    var releasedAttemptID: String?
    var draftPlacement: Bool?
    var nativeEventID: String?
    var controlReceipt: ConversationControlReceipt?
    var unitID: String?
    var launchID: String?
    var conversationRevision: UInt64?
    var draftKey: String?
    var restoresDraft: Bool?
    var phase = Phase.submitting
    var failure: Envelope?
    var transcriptEvent: String?
    var binding: ConversationBinding { ConversationBinding(unitID: unitID, launchID: launchID, revision: conversationRevision) }
    var label: String {
        switch phase {
        case .submitting: "Sending…"
        case .accepted: "Checking delivery…"
        case .queued: "Queued"
        case .attempted: "Checking delivery…"
        case .delivered: isControlled ? "Conversation cleared" : placesDraft ? "Placed in Terminal · press Return there" : "Sent"
        case .unknown: "Delivery uncertain"
        case .notAttempted: "Not sent"
        case .drafted: "Placed in Terminal · press Return there"
        case .cancelled: inputMayHaveBeenAttempted ? "Dismissed" : "Cancelled before input"
        }
    }
    var canRecoverDraft: Bool {
        phase == .notAttempted && restoresDraft != false && (!text.isEmpty || !attachments.isEmpty)
    }
    var placesDraft: Bool { (draftPlacement ?? Self.capturedDraftMode(command)) || phase == .drafted }
    static func capturedDraftMode(_ command: [String]) -> Bool {
        guard command.first == "send" else { return false }
        var index = 2
        while index < command.count {
            switch command[index] {
            case "--draft": return true
            case "--queue": index += 1
            case "--text", "--attach", "--attach-range", "--attachment", "--launch-id", "--conversation-revision": index += 2
            default: return false
            }
        }
        return false
    }
    var fenced: Bool { [.submitting, .accepted, .attempted, .unknown].contains(phase) }
    var isControlled: Bool { phase == .delivered && controlReceipt?.follows(session: session, revision: conversationRevision) == true }
    var settled: Bool { transcriptEvent != nil || phase == .cancelled || isControlled }
    func blocksInput(to current: ConversationBinding) -> Bool { fenced && phase != .unknown && !binding.isEarlierConversation(than: current) }
    var inputMayHaveBeenAttempted: Bool { attemptObserved == true || phase == .attempted || ["terminal_delivery_unknown", "decision_delivery_unknown", "not_submitted"].contains(failure?.code ?? "") }
    mutating func complete(_ result: Envelope) {
        guard ![.delivered, .drafted, .cancelled].contains(phase) else { return }
        if result.data?["control_receipt"] != nil {
            if let operationID, let received = result.data?["operation_id"]?.string, operationID != received { return }
            if let messageID, let received = result.data?["message_id"]?.string, messageID != received { return }
        }
        operationID = result.data?["operation_id"]?.string ?? result.error?.details?["operation_id"]?.string ?? operationID
        messageID = result.data?["message_id"]?.string ?? result.error?.details?["message_id"]?.string ?? messageID
        if result.succeeded {
            if let value = result.data?["revision"]?.number, let revision = Int(exactly: value) {
                queueRevision = max(queueRevision ?? 0, revision)
            }
            switch result.data?["result"]?.string {
            case "queued": if ![.attempted, .unknown].contains(phase) { phase = .queued }
            case "sent":
                if let raw = result.data?["control_receipt"] {
                    if !placesDraft, let receipt = raw.decode(ConversationControlReceipt.self), receipt.follows(session: session, revision: conversationRevision) {
                        controlReceipt = receipt; phase = .delivered; nativeEventID = nil; transcriptEvent = nil
                    } else { phase = .unknown }
                } else { phase = placesDraft ? .drafted : .delivered }
                attemptObserved = true
            case "drafted": draftPlacement = true; phase = .drafted; attemptObserved = true; nativeEventID = nil; transcriptEvent = nil
            case "cancelled": if !inputMayHaveBeenAttempted { phase = .cancelled }
            default: phase = .unknown
            }
            failure = phase == .unknown ? .local("operation_outcome_unknown", "Message acceptance could not be verified", hint: "Inspect the operation and queue before retrying.") : nil
        } else {
            if ["terminal_delivery_unknown", "decision_delivery_unknown", "not_submitted"].contains(result.code ?? "") { attemptObserved = true }
            phase = operationID != nil || messageID != nil || ["operation_outcome_unknown", "terminal_delivery_unknown", "decision_delivery_unknown", "not_submitted"].contains(result.code ?? "") ? .unknown : .notAttempted
            failure = result
        }
    }
    mutating func observe(_ message: QueuedMessage, revision: Int? = nil, authoritative: Bool = false) {
        guard matches(message) else { return }
        if let previous = queueRevision, let revision, revision < previous { return }
        if isControlled { return }
        if message.status == "delivered", message.control_receipt != nil {
            guard !placesDraft, let receipt = message.controlReceipt,
                  messageID == message.id || operationID != nil && operationID == message.operation,
                  conversationRevision == message.conversation_revision || conversationRevision == nil && unitID != nil,
                  session == nil || session == message.session_id else { return }
            controlReceipt = receipt; phase = .delivered; failure = nil; nativeEventID = nil; transcriptEvent = nil
        }
        let release = message.notAttemptedID
        let releasesReservation = release != nil && release != releasedAttemptID
            && revision.map { $0 > (queueRevision ?? $0) } == true
            && messageID == message.id && operationID != nil && operationID == message.operation
            && conversationRevision == message.conversation_revision && message.native_event_id == nil
            && (phase == .attempted || phase == .unknown && !inputMayHaveBeenAttempted)
            && !["terminal_delivery_unknown", "decision_delivery_unknown", "not_submitted"].contains(failure?.code ?? "")
        queueRevision = revision ?? queueRevision
        if unitID != nil, conversationRevision == nil { conversationRevision = message.conversation_revision }
        messageID = message.id; operationID = message.operation ?? operationID
        hostCreated = message.created ?? hostCreated
        session = message.session_id ?? session
        queuedText = message.text; queuedAttachments = message.attachments
        if message.draft == true { draftPlacement = true }
        nativeEventID = placesDraft ? nil : message.native_event_id ?? nativeEventID
        if placesDraft {
            transcriptEvent = nil
            if phase == .delivered { phase = .drafted; failure = nil }
        }
        guard ![.delivered, .drafted, .cancelled].contains(phase) else { return }
        switch message.status {
        case "pending":
            if releasesReservation { phase = .queued; attemptObserved = false }
            else if ![.attempted, .unknown].contains(phase) || phase == .unknown && !inputMayHaveBeenAttempted && authoritative && revision != nil && release == nil { phase = .queued }
            if phase == .queued { releasedAttemptID = release ?? releasedAttemptID }
        case "delivering":
            releasedAttemptID = release ?? releasedAttemptID
            if phase != .unknown { phase = .attempted }
        case "delivered": attemptObserved = true; phase = placesDraft ? .drafted : .delivered
        case "delivery_unknown": attemptObserved = true; phase = .unknown
        default: return
        }
        if !fenced { failure = nil }
    }
    func matches(_ message: QueuedMessage) -> Bool {
        if let revision = conversationRevision, let received = message.conversation_revision, revision != received { return false }
        if let messageID, message.id != messageID { return false }
        if let operationID, let received = message.operation, operationID != received { return false }
        return message.id == messageID || operationID != nil && message.operation == operationID
    }
    static func retained(_ inputs: [Self]) -> [Self] {
        let settled = Set(inputs.filter(\.settled).suffix(100).map(\.id))
        return inputs.filter { !$0.settled || settled.contains($0.id) }
    }
}

@MainActor final class ConversationDrafts {
    struct Draft: Codable, Equatable {
        var text = ""
        var session: String?
        var slashSelection = 0
        var slashDismissed: String?
        var failure: Envelope?
        var command: [String] = []
        var attachments: [DraftAttachment]? = nil
        var attachmentFailure: Envelope? = nil
        var attachmentCommand: [String]? = nil
        var inputs: [ConversationInput]? = nil
        var boundSession: String? = nil
        var binding: ConversationBinding? = nil
        var title: String? = nil

        var retainedPaths: Set<String> {
            var paths = Set((attachments ?? []).map(\.path))
            for input in inputs ?? [] where input.fenced || input.phase == .queued || input.canRecoverDraft {
                paths.formUnion(input.attachments.map(\.path))
            }
            return paths
        }
    }
    struct Recovery: Identifiable {
        let id: String
        let draft: Draft
        var host: String { String(id.prefix { $0 != "|" }) }
        var title: String { draft.title ?? "Previous conversation" }
        func canRecover(on host: String) -> Bool { self.host == host || (draft.attachments ?? []).isEmpty }
    }
    static let delay: TimeInterval = 0.3
    static let retention: TimeInterval = 30 * 86_400
    static let contentRetention: TimeInterval = 180 * 86_400
    static let cap = 400
    private static let live = NSHashTable<ConversationDrafts>.weakObjects()

    private let defaults: UserDefaults
    private var values: [String: Draft] = [:]
    private var stored: Set<String> = []
    private var dirty: Set<String> = []
    private var durable = false
    private var indexDirty = false
    private var seen: [String: Double] = [:]
    private var seenDirty = false
    private var pending: Task<Void, Never>?
    private let writer: DraftWriter

    private let attachmentDirectory: URL?
    var otherOwners: @MainActor () -> Set<String> = { [] }

    init(defaults: UserDefaults = .standard, attachmentDirectory: URL? = nil) {
        self.attachmentDirectory = attachmentDirectory
        self.defaults = defaults
        writer = DraftWriter(defaults: defaults)
        Self.live.add(self)
    }

    func removeCopies(_ paths: some Sequence<String>) {
        guard let attachmentDirectory else { return }
        var copies = Set(paths).filter {
            URL(fileURLWithPath: $0, isDirectory: false).deletingLastPathComponent().path == attachmentDirectory.path
        }
        guard !copies.isEmpty else { return }
        copies.subtract(otherOwners())
        for key in durable ? stored : Set(values.keys) where !copies.isEmpty {
            if let draft = values[key] ?? decode(key) { copies.subtract(draft.retainedPaths) }
        }
        for path in copies { _ = unlink(path) }
    }

    func referencedPaths() -> Set<String>? {
        guard durable, defaults.data(forKey: DraftWriter.legacyKey) == nil else { return nil }
        var paths = otherOwners()
        for owner in Self.live.allObjects where owner.defaults === defaults {
            owner.flush()
            for draft in owner.values.values { paths.formUnion(draft.retainedPaths) }
        }
        for key in stored.union(defaults.stringArray(forKey: DraftWriter.indexKey) ?? []) where values[key] == nil {
            guard let draft = decode(key) else {
                if defaults.object(forKey: DraftWriter.storageKey(key)) == nil { continue }
                return nil
            }
            paths.formUnion(draft.retainedPaths)
        }
        return paths
    }

    func configure(durable: Bool) {
        guard self.durable != durable else { return }
        if !durable { flush() }
        self.durable = durable
        guard durable else { return }
        values.removeAll(); stored.removeAll(); dirty.removeAll(); indexDirty = false; seen.removeAll(); seenDirty = false
        for other in Self.live.allObjects where other !== self && other.defaults === defaults { other.flush() }
        if let index = defaults.stringArray(forKey: DraftWriter.indexKey) { stored = Set(index); prune(); return }
        guard let data = defaults.data(forKey: DraftWriter.legacyKey),
              let saved = try? JSONDecoder().decode([String: Draft].self, from: data) else { return }
        values = saved
        stored = Set(saved.keys)
        dirty = stored
        indexDirty = true
        flush()
        defaults.removeObject(forKey: DraftWriter.legacyKey)
    }

    private func load(_ key: String, touching: Bool = true) -> Draft? {
        if touching, durable, stored.contains(key) { touch(key) }
        if let value = values[key] { return value }
        guard durable, stored.contains(key), let saved = decode(key) else { return nil }
        values[key] = saved
        return saved
    }

    private func decode(_ key: String) -> Draft? {
        defaults.data(forKey: DraftWriter.storageKey(key)).flatMap { try? JSONDecoder().decode(Draft.self, from: $0) }
    }

    private func touch(_ key: String, now: Date = Date()) {
        let time = now.timeIntervalSince1970
        if time - (seen[key] ?? 0) >= 86_400 { seen[key] = time; seenDirty = true }
    }

    func prune(now: Date = Date()) {
        guard durable else { return }
        let time = now.timeIntervalSince1970
        seen = (defaults.dictionary(forKey: DraftWriter.seenKey) as? [String: Double] ?? [:]).filter { stored.contains($0.key) }
        for key in stored where seen[key] == nil { seen[key] = time; seenDirty = true }
        func age(_ key: String) -> Double { time - (seen[key] ?? time) }
        func content(_ key: String) -> Bool {
            guard let draft = decode(key) else { return false }
            return !draft.text.isEmpty || !draft.retainedPaths.isEmpty || (draft.inputs ?? []).contains(where: \.canRecoverDraft)
        }
        var expired = stored.filter { age($0) > Self.retention && (age($0) > Self.contentRetention || !content($0)) }
        let kept = stored.subtracting(expired)
        if kept.count > Self.cap {
            let ranked = kept.map { (key: $0, content: content($0), age: age($0)) }.sorted { ($0.content ? 0 : 1, $0.age, $0.key) > ($1.content ? 0 : 1, $1.age, $1.key) }
            expired.formUnion(ranked.prefix(kept.count - Self.cap).map(\.key))
        }
        guard !expired.isEmpty || seenDirty else { return }
        writer.drain()
        var released = Set<String>()
        for key in expired {
            released.formUnion(decode(key)?.retainedPaths ?? [])
            stored.remove(key); seen.removeValue(forKey: key)
            defaults.removeObject(forKey: DraftWriter.storageKey(key))
        }
        defaults.set(stored.sorted(), forKey: DraftWriter.indexKey)
        defaults.set(seen, forKey: DraftWriter.seenKey)
        seenDirty = false
        removeCopies(released)
    }

    func get(_ key: String) -> Draft { load(key) ?? Draft() }

    func recoverable(excluding key: String?) -> [Recovery] {
        Set(values.keys).union(stored).compactMap { id in
            guard id != key, let draft = load(id, touching: false), !draft.text.isEmpty || !(draft.attachments ?? []).isEmpty else { return nil }
            return Recovery(id: id, draft: draft)
        }.sorted { ($0.host, $0.title, $0.id) < ($1.host, $1.title, $1.id) }
    }

    func recover(_ entry: Recovery, into key: String) -> Bool {
        guard entry.id != key, var source = load(entry.id), var destination = load(key),
              source.text == entry.draft.text, source.attachments == entry.draft.attachments,
              entry.canRecover(on: String(key.prefix { $0 != "|" })),
              destination.text.isEmpty, (destination.attachments ?? []).isEmpty else { return false }
        destination.text = source.text; destination.attachments = source.attachments
        destination.attachmentFailure = nil; destination.attachmentCommand = []
        source.text = ""; source.attachments = []; source.attachmentFailure = nil; source.attachmentCommand = []
        store(source, key: entry.id); store(destination, key: key)
        flush()
        return true
    }

    func migrate(_ legacy: String, to key: String, unitID: String?) -> String {
        guard legacy != key, load(key) == nil, let saved = load(legacy) else { return key }
        if (saved.inputs ?? []).contains(where: { $0.unitID == nil || $0.unitID != unitID }) { return legacy }
        values.removeValue(forKey: legacy)
        dirty.remove(legacy)
        if durable, stored.remove(legacy) != nil {
            indexDirty = true; seen.removeValue(forKey: legacy); seenDirty = true
            writer.drain()
            defaults.removeObject(forKey: DraftWriter.storageKey(legacy))
        }
        store(saved, key: key)
        flush()
        return key
    }

    func put(_ value: Draft, key: String, consumingTextFrom source: String? = nil, matchingText: String? = nil) {
        var saved = value
        if let inputs = saved.inputs { saved.inputs = ConversationInput.retained(inputs) }
        if let source, source != key, var draft = load(source), draft.text == matchingText, (draft.attachments ?? []).isEmpty {
            draft.text = ""; store(draft, key: source)
        }
        let prior = durable ? load(key) : nil
        store(saved, key: key)
        if let prior, prior.attachments != saved.attachments || prior.inputs != saved.inputs {
            removeCopies(prior.retainedPaths.subtracting(saved.retainedPaths))
        }
    }

    private func store(_ value: Draft, key: String) {
        if load(key) == value { return }
        values[key] = value
        guard durable else { return }
        dirty.insert(key)
        if stored.insert(key).inserted { indexDirty = true }
        touch(key)
        guard pending == nil else { return }
        pending = Task { [weak self] in
            try? await Task.sleep(nanoseconds: UInt64(Self.delay * 1_000_000_000))
            guard !Task.isCancelled else { return }
            self?.flush(wait: false)
        }
    }

    private func batch() -> DraftBatch {
        pending?.cancel(); pending = nil
        var drafts: [String: Draft] = [:]
        for key in dirty { drafts[key] = values[key] }
        dirty.removeAll()
        defer { indexDirty = false; seenDirty = false }
        return DraftBatch(drafts: drafts, index: indexDirty ? stored.sorted() : nil, seen: seenDirty ? seen : nil)
    }

    func flush(wait: Bool = true) {
        guard durable else { return }
        if !dirty.isEmpty || indexDirty || seenDirty { writer.save(batch()) }
        if wait { writer.drain() }
    }
}

struct DraftBatch: @unchecked Sendable {
    var drafts: [String: ConversationDrafts.Draft]
    var index: [String]?
    var seen: [String: Double]?
}

final class DraftWriter: @unchecked Sendable {
    static let legacyKey = "conversationDrafts.v1"
    static let indexKey = "conversationDrafts.v2.index"
    static let seenKey = "conversationDrafts.v2.seen"
    static func storageKey(_ key: String) -> String { "conversationDrafts.v2." + key }
    private let defaults: UserDefaults
    private let queue = DispatchQueue(label: "airship.drafts", qos: .utility)
    init(defaults: UserDefaults) { self.defaults = defaults }
    func save(_ batch: DraftBatch) { queue.async { self.saveNow(batch) } }
    func drain() { queue.sync {} }
    private func saveNow(_ batch: DraftBatch) {
        let encoder = JSONEncoder()
        for (key, draft) in batch.drafts {
            if let data = try? encoder.encode(draft) { defaults.set(data, forKey: Self.storageKey(key)) }
        }
        if let index = batch.index { defaults.set(index, forKey: Self.indexKey) }
        if let seen = batch.seen { defaults.set(seen, forKey: Self.seenKey) }
    }
}
